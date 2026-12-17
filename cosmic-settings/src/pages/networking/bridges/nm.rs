// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: NetworkManager side of the bridges and VLAN page.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nmrs::models::Property;
use nmrs::raw::zbus;
use nmrs::raw::zvariant::{OwnedObjectPath, Value};
use nmrs::{NetworkManager, SavedConnection};

use super::super::backend::{self, Error, RawSettings, section};

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const NM_ACTIVE_CONNECTION: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";

/// `user.data` key of a bridge: the uuid of the card profile the bridge took over.
const SOURCE_KEY: &str = "fun.wmde.bridge-source";

/// Kernel limit on an interface name, without the terminating NUL.
pub const IFNAME_MAX: usize = 15;

/// Highest VLAN number; 0 and 4095 are reserved by 802.1Q.
pub const VLAN_MAX: u16 = 4094;

/// Autoconnect priority of a port profile: above the card's own profiles, so the card comes up
/// as a port after a reboot while those profiles stay untouched.
const PORT_PRIORITY: i32 = 10;

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub cards: Vec<Card>,
    pub bridges: Vec<Bridge>,
    pub vlans: Vec<Vlan>,
    /// Interface names in use by devices or saved profiles.
    pub taken: HashSet<String>,
    /// QEMU's bridge helper is installed, so the ACL of each bridge matters.
    pub qemu: bool,
    /// The ACL file could not be read or holds a line QEMU refuses; every `acl` is then off.
    pub acl_unreadable: bool,
}

#[derive(Clone, Debug)]
pub struct Card {
    pub interface: String,
    pub path: OwnedObjectPath,
    pub mac: String,
    /// Interface of the bridge the card is a port of.
    pub bridge: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Bridge {
    pub uuid: Arc<str>,
    pub interface: String,
    pub ports: Vec<String>,
    pub active: bool,
    /// What QEMU's ACL says about the bridge.
    pub acl: wmde_bridge_acl::Access,
}

#[derive(Clone, Debug)]
pub struct Vlan {
    pub uuid: Arc<str>,
    pub interface: String,
    pub parent: String,
    pub number: u32,
    pub active: bool,
}

/// What the new-bridge dialog asks for.
#[derive(Clone, Debug)]
pub struct NewBridge {
    pub name: String,
    pub port: Option<Card>,
    /// Take over the IP settings of the card's current profile instead of DHCP.
    pub copy_ip: bool,
}

pub async fn snapshot(nm: &NetworkManager) -> Result<Snapshot, Error> {
    let (devices, saved, active) = futures::join!(
        nm.list_devices(),
        nm.list_saved_connections(),
        active_uuids(nm)
    );
    let devices = devices?;
    let saved = saved?;
    let active = active.unwrap_or_else(|why| {
        tracing::warn!(%why, "failed to read the active connections");
        HashSet::new()
    });

    let mut snapshot = Snapshot::default();

    for connection in &saved {
        let active = active.contains(&connection.uuid);
        let uuid = Arc::<str>::from(connection.uuid.as_str());
        match connection.connection_type.as_str() {
            "bridge" => snapshot.bridges.push(Bridge {
                uuid,
                interface: interface_of(connection),
                ports: Vec::new(),
                active,
                acl: wmde_bridge_acl::Access::default(),
            }),
            "vlan" => snapshot.vlans.push(Vlan {
                uuid,
                interface: interface_of(connection),
                parent: vlan_parent(connection),
                number: connection
                    .get_property(Property::<u32>::new("vlan", "id"))
                    .unwrap_or_default(),
                active,
            }),
            _ => {}
        }

        if let Some(interface) = &connection.interface_name {
            snapshot.taken.insert(interface.clone());
        }
    }

    for connection in &saved {
        let (Some(controller), Some(card)) = (port_of(connection), &connection.interface_name)
        else {
            continue;
        };

        if let Some(bridge) = snapshot
            .bridges
            .iter_mut()
            .find(|bridge| *bridge.uuid == controller || bridge.interface == controller)
        {
            bridge.ports.push(card.clone());
        }
    }

    for device in devices {
        snapshot.taken.insert(device.interface.clone());

        if device.device_type != nmrs::DeviceType::Ethernet {
            continue;
        }

        let Ok(path) = OwnedObjectPath::try_from(device.path.as_str()) else {
            continue;
        };

        let bridge = snapshot
            .bridges
            .iter()
            .find(|bridge| bridge.ports.contains(&device.interface))
            .map(|bridge| bridge.interface.clone());

        snapshot.cards.push(Card {
            interface: device.interface,
            path,
            mac: device.identity.current_mac,
            bridge,
        });
    }

    snapshot.qemu = wmde_bridge_acl::qemu_installed();
    if snapshot.qemu {
        let names: Vec<&str> = snapshot
            .bridges
            .iter()
            .map(|bridge| bridge.interface.as_str())
            .collect();
        match wmde_bridge_acl::access(&names) {
            Ok(access) => {
                for (bridge, access) in snapshot.bridges.iter_mut().zip(access) {
                    bridge.acl = access;
                }
            }
            Err(why) => {
                tracing::warn!(%why, "failed to read QEMU's bridge ACL");
                snapshot.acl_unreadable = true;
            }
        }
    }

    snapshot.cards.sort_by(|a, b| a.interface.cmp(&b.interface));
    snapshot
        .bridges
        .sort_by(|a, b| a.interface.cmp(&b.interface));
    snapshot
        .vlans
        .sort_by(|a, b| (&a.parent, a.number).cmp(&(&b.parent, b.number)));

    Ok(snapshot)
}

/// Creates the bridge, its port and brings them up. Returns the uuid of the bridge.
///
/// The card's own profiles stay as they are: the port outranks them by autoconnect priority,
/// and they come back by themselves once the bridge is gone.
pub async fn create_bridge(nm: &NetworkManager, request: NewBridge) -> Result<Arc<str>, Error> {
    let uuid = uuid::Uuid::new_v4().to_string();

    let source = match &request.port {
        Some(card) => current_profile(nm, &card.path).await.unwrap_or_else(|why| {
            tracing::warn!(%why, card = card.interface, "failed to read the card's profile");
            None
        }),
        None => None,
    };

    let connection = section([
        ("type", Value::from("bridge")),
        ("id", Value::from(request.name.as_str())),
        ("uuid", Value::from(uuid.as_str())),
        ("interface-name", Value::from(request.name.as_str())),
        ("autoconnect", Value::from(true)),
        // NM_TERNARY_TRUE: activating the bridge brings its ports up.
        ("autoconnect-slaves", Value::from(1i32)),
    ])?;

    // Without STP the port forwards at once instead of after the 2 x 15 s listening delay.
    let mut bridge = section([("stp", Value::from(false))])?;

    let mut settings = RawSettings::new();

    let (ipv4, ipv6) = match &request.port {
        // Nothing answers DHCP on a bridge without a port: link-local comes up at once.
        None => (method("link-local")?, method("link-local")?),
        Some(card) => {
            // The card's MAC keeps the DHCP lease and the address the network knows.
            if let Some(mac) = parse_mac(&card.mac) {
                bridge.insert("mac-address".into(), backend::owned(Value::from(mac))?);
            }

            if let Some(source) = &source {
                let data = HashMap::from([(SOURCE_KEY.to_owned(), source.clone())]);
                settings.insert("user".into(), section([("data", Value::from(data))])?);
            }

            match &source {
                Some(source) if request.copy_ip => copied_ip(nm, source).await?,
                _ => (method("auto")?, method("auto")?),
            }
        }
    };

    settings.extend([
        ("connection".to_owned(), connection),
        ("bridge".to_owned(), bridge),
        ("ipv4".to_owned(), ipv4),
        ("ipv6".to_owned(), ipv6),
    ]);
    let bridge_path = backend::add_connection(nm, &settings).await?;

    let Some(card) = request.port else {
        if let Err(why) = backend::activate(nm, bridge_path, None).await {
            tracing::warn!(%why, "failed to activate the new bridge");
        }
        return Ok(Arc::from(uuid));
    };

    let port_settings = RawSettings::from([
        (
            "connection".to_owned(),
            section([
                ("type", Value::from("802-3-ethernet")),
                (
                    "id",
                    Value::from(format!("{}: {}", request.name, card.interface)),
                ),
                ("uuid", Value::from(uuid::Uuid::new_v4().to_string())),
                ("interface-name", Value::from(card.interface.as_str())),
                ("master", Value::from(uuid.as_str())),
                ("slave-type", Value::from("bridge")),
                ("autoconnect", Value::from(true)),
                ("autoconnect-priority", Value::from(PORT_PRIORITY)),
            ])?,
        ),
        ("802-3-ethernet".to_owned(), HashMap::new()),
    ]);

    let port_path = match backend::add_connection(nm, &port_settings).await {
        Ok(path) => path,
        Err(why) => {
            if let Err(undo) = backend::delete_connection(nm, &bridge_path).await {
                tracing::error!(%undo, "failed to remove the half-made bridge");
            }
            return Err(why);
        }
    };

    // Activating the port brings its bridge up with it and takes the card off its old profile.
    if let Err(why) = backend::activate(nm, port_path, Some(card.path)).await {
        tracing::warn!(%why, "failed to activate the new bridge port");
    }

    Ok(Arc::from(uuid))
}

/// Removes the bridge with its ports and the VLANs on it, and brings the card's former profile
/// back up.
pub async fn dismantle_bridge(nm: &NetworkManager, uuid: &str) -> Result<(), Error> {
    let saved = nm.list_saved_connections().await?;
    let bridge = saved
        .iter()
        .find(|connection| connection.uuid == uuid)
        .ok_or_else(|| Error::Message(format!("no bridge {uuid}")))?;
    let interface = interface_of(bridge);
    let source = backend::user_data(bridge).remove(SOURCE_KEY);

    let ports: Vec<&SavedConnection> = saved
        .iter()
        .filter(|connection| {
            port_of(connection)
                .is_some_and(|controller| controller == uuid || controller == interface)
        })
        .collect();
    let vlans = saved.iter().filter(|connection| {
        connection.connection_type == "vlan" && vlan_parent(connection) == interface
    });

    for connection in vlans.chain(ports.iter().copied()) {
        backend::delete_connection(nm, &connection.path).await?;
    }
    backend::delete_connection(nm, &bridge.path).await?;

    let Some(source) = source.and_then(|source| saved.iter().find(|c| c.uuid == source)) else {
        return Ok(());
    };

    for card in ports
        .iter()
        .filter_map(|port| port.interface_name.as_deref())
    {
        match nm.get_device_by_interface(card).await {
            Ok(device) => {
                if let Err(why) = backend::activate(nm, source.path.clone(), Some(device)).await {
                    tracing::warn!(%why, card, "failed to bring the card's profile back");
                }
                break;
            }
            Err(why) => tracing::warn!(%why, card, "no device for the former port"),
        }
    }

    Ok(())
}

/// Creates a VLAN interface, automatic on both families. Returns its uuid.
pub async fn create_vlan(
    nm: &NetworkManager,
    parent: &str,
    number: u16,
    interface: &str,
) -> Result<Arc<str>, Error> {
    let uuid = uuid::Uuid::new_v4().to_string();
    let settings = RawSettings::from([
        (
            "connection".to_owned(),
            section([
                ("type", Value::from("vlan")),
                ("id", Value::from(interface)),
                ("uuid", Value::from(uuid.as_str())),
                ("interface-name", Value::from(interface)),
                ("autoconnect", Value::from(true)),
            ])?,
        ),
        (
            "vlan".to_owned(),
            section([
                ("parent", Value::from(parent)),
                ("id", Value::from(u32::from(number))),
            ])?,
        ),
        ("ipv4".to_owned(), method("auto")?),
        ("ipv6".to_owned(), method("auto")?),
    ]);

    let path = backend::add_connection(nm, &settings).await?;
    if let Err(why) = backend::activate(nm, path, None).await {
        tracing::warn!(%why, "failed to activate the new VLAN");
    }

    Ok(Arc::from(uuid))
}

/// Deletes one saved profile.
pub async fn remove(nm: &NetworkManager, uuid: &str) -> Result<(), Error> {
    let connection = nm.get_saved_connection(uuid).await?;
    backend::delete_connection(nm, &connection.path).await
}

/// Brings a bridge or a VLAN up; NetworkManager finds or creates the device.
pub async fn connect(nm: &NetworkManager, uuid: &str) -> Result<(), Error> {
    let connection = nm.get_saved_connection(uuid).await?;
    backend::activate(nm, connection.path, None).await
}

/// A valid name for a new interface: what the kernel accepts, in a portable alphabet.
pub fn valid_interface_name(name: &str) -> bool {
    (1..=IFNAME_MAX).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The first `br0`, `br1`, ... not in use.
pub fn free_bridge_name(taken: &HashSet<String>) -> String {
    (0..)
        .map(|number| format!("br{number}"))
        .find(|name| !taken.contains(name))
        .expect("an unbounded range has a free name")
}

/// `<parent>.<number>`, the usual VLAN name; `vlan<number>` when that is too long.
pub fn vlan_interface_name(parent: &str, number: u16) -> String {
    let name = format!("{parent}.{number}");
    if name.len() <= IFNAME_MAX {
        name
    } else {
        format!("vlan{number}")
    }
}

fn interface_of(connection: &SavedConnection) -> String {
    connection
        .interface_name
        .clone()
        .unwrap_or_else(|| connection.id.clone())
}

fn vlan_parent(connection: &SavedConnection) -> String {
    connection
        .get_property(Property::<String>::new("vlan", "parent"))
        .unwrap_or_default()
}

/// The controller of a bridge port profile.
fn port_of(connection: &SavedConnection) -> Option<String> {
    use nmrs::models::properties::connection::{PORT_TYPE, SLAVE_TYPE};

    let port_type = connection
        .get_property(PORT_TYPE)
        .or_else(|| connection.get_property(SLAVE_TYPE));
    (port_type.as_deref() == Some("bridge"))
        .then(|| backend::controller_of(connection))
        .flatten()
}

fn method(method: &str) -> Result<HashMap<String, nmrs::raw::zvariant::OwnedValue>, Error> {
    section([("method", Value::from(method))])
}

/// `aa:bb:cc:dd:ee:ff` as six bytes.
fn parse_mac(text: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = text
        .split(':')
        .map(|part| u8::from_str_radix(part, 16).ok())
        .collect::<Option<_>>()?;
    (bytes.len() == 6).then_some(bytes)
}

/// The `ipv4` and `ipv6` sections of a profile, for a bridge that takes over its card.
async fn copied_ip(
    nm: &NetworkManager,
    uuid: &str,
) -> Result<
    (
        HashMap<String, nmrs::raw::zvariant::OwnedValue>,
        HashMap<String, nmrs::raw::zvariant::OwnedValue>,
    ),
    Error,
> {
    let mut settings: RawSettings = nm.get_saved_connection_raw(uuid).await?;
    let mut take = |family: &str| {
        let mut section = settings.remove(family).unwrap_or_default();
        // The legacy keys repeat `address-data` and `route-data`; when both are sent,
        // NetworkManager reads only the legacy ones.
        section.remove("addresses");
        section.remove("routes");
        if section.is_empty() {
            method("auto")
        } else {
            Ok(section)
        }
    };

    Ok((take("ipv4")?, take("ipv6")?))
}

/// The uuid of the profile active on a device.
async fn current_profile(
    nm: &NetworkManager,
    device: &OwnedObjectPath,
) -> Result<Option<String>, Error> {
    let dbus = nm.dbus_connection();
    let device = zbus::Proxy::new(dbus, NM_DEST, device.clone(), NM_DEVICE).await?;
    let active: OwnedObjectPath = device.get_property("ActiveConnection").await?;
    if active.as_str() == "/" {
        return Ok(None);
    }

    let active = zbus::Proxy::new(dbus, NM_DEST, active, NM_ACTIVE_CONNECTION).await?;
    Ok(Some(active.get_property("Uuid").await?))
}

async fn active_uuids(nm: &NetworkManager) -> Result<HashSet<String>, Error> {
    let dbus = nm.dbus_connection();
    let manager = zbus::Proxy::new(dbus, NM_DEST, NM_PATH, NM_IFACE).await?;
    let paths: Vec<OwnedObjectPath> = manager.get_property("ActiveConnections").await?;

    let mut uuids = HashSet::new();
    for path in paths {
        let active = zbus::Proxy::new(dbus, NM_DEST, path, NM_ACTIVE_CONNECTION).await?;
        match active.get_property::<String>("Uuid").await {
            Ok(uuid) => {
                uuids.insert(uuid);
            }
            // The connection went down between the two calls.
            Err(why) => tracing::debug!(%why, "active connection vanished"),
        }
    }

    Ok(uuids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_names() {
        assert!(valid_interface_name("br0"));
        assert!(valid_interface_name("enp0s31f6.4094"));
        assert!(!valid_interface_name(""));
        assert!(!valid_interface_name("."));
        assert!(!valid_interface_name("a-name-too-long-x"));
        assert!(!valid_interface_name("br 0"));
        assert!(!valid_interface_name("br/0"));
        assert!(!valid_interface_name("міст"));
    }

    #[test]
    fn bridge_names_skip_taken_ones() {
        let taken = HashSet::from(["br0".to_owned(), "br2".to_owned()]);
        assert_eq!(free_bridge_name(&taken), "br1");
        assert_eq!(free_bridge_name(&HashSet::new()), "br0");
    }

    #[test]
    fn vlan_names_fit_the_kernel_limit() {
        assert_eq!(vlan_interface_name("enp0s3", 10), "enp0s3.10");
        assert_eq!(vlan_interface_name("enp0s31f6", 4094), "enp0s31f6.4094");
        assert_eq!(vlan_interface_name("enx001122334455", 10), "vlan10");
    }

    #[test]
    fn macs() {
        assert_eq!(
            parse_mac("08:00:27:AB:cd:01"),
            Some(vec![0x08, 0x00, 0x27, 0xab, 0xcd, 0x01])
        );
        assert_eq!(parse_mac("08:00:27"), None);
        assert_eq!(parse_mac(""), None);
        assert_eq!(parse_mac("zz:00:27:ab:cd:01"), None);
    }
}
