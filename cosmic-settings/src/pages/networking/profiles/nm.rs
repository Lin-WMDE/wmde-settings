// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: NetworkManager side of the network profiles.
//!
//! A profile owns the wired connections, bridges, their ports and VLANs that carry its mark in
//! `user.data`; everything else - Wi-Fi networks, VPNs, connections made by other tools -
//! belongs to every profile. Switching turns autoconnect on for the profile's own connections
//! and off for the other profiles', and brings each card up on the profile's connection.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nmrs::models::Property;
use nmrs::raw::zvariant::{OwnedObjectPath, Value};
use nmrs::{NetworkManager, SavedConnection, SettingsPatch};

use super::super::backend::{self, Error, RawSettings, section};
use super::store::{self, PROFILE_KEY, Profiles};

const OPENCONNECT: &str = "org.freedesktop.NetworkManager.openconnect";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ethernet,
    /// An Ethernet connection that is a port of a bridge or another controller.
    Port,
    Bridge,
    Vlan,
    Wifi,
    /// A VPN plugin connection.
    Vpn,
    WireGuard,
    Other,
}

impl Kind {
    /// What a profile owns.
    fn profiled(self) -> bool {
        matches!(
            self,
            Self::Ethernet | Self::Port | Self::Bridge | Self::Vlan
        )
    }
}

#[derive(Clone, Debug)]
pub struct Conn {
    pub uuid: Arc<str>,
    pub path: OwnedObjectPath,
    pub id: String,
    pub kind: Kind,
    pub interface: Option<String>,
    /// The controller of a port, by uuid or interface name.
    pub controller: Option<String>,
    pub user_data: HashMap<String, String>,
    pub autoconnect: bool,
    pub secondaries: Vec<String>,
    /// A VPN that cannot come up without its user: it signs in, or a secret is not kept in the
    /// profile.
    pub needs_user: bool,
    pub active: bool,
}

impl Conn {
    /// The profile the connection belongs to; `None` is every profile.
    pub fn profile(&self) -> Option<&str> {
        self.user_data.get(PROFILE_KEY).map(String::as_str)
    }
}

#[derive(Clone, Debug)]
pub struct Card {
    pub interface: String,
    pub path: OwnedObjectPath,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Wired cards.
    pub cards: Vec<Card>,
    pub connections: Vec<Conn>,
}

impl Snapshot {
    pub fn get(&self, uuid: &str) -> Option<&Conn> {
        self.connections.iter().find(|conn| &*conn.uuid == uuid)
    }

    /// The connections a profile may keep on: VPN plugins and WireGuard.
    pub fn vpns(&self) -> impl Iterator<Item = &Conn> {
        self.connections
            .iter()
            .filter(|conn| matches!(conn.kind, Kind::Vpn | Kind::WireGuard))
    }

    /// The connections only this profile has.
    pub fn of_profile<'a>(&'a self, profile: &'a str) -> impl Iterator<Item = &'a Conn> {
        self.connections
            .iter()
            .filter(move |conn| conn.profile() == Some(profile))
    }
}

pub async fn snapshot(nm: &NetworkManager) -> Result<Snapshot, Error> {
    let (devices, saved, active) = futures::join!(
        nm.list_devices(),
        nm.list_saved_connections(),
        backend::active_uuids(nm)
    );
    let active = active.unwrap_or_else(|why| {
        tracing::warn!(%why, "failed to read the active connections");
        HashSet::new()
    });

    let mut cards: Vec<Card> = devices?
        .into_iter()
        .filter(|device| device.device_type == nmrs::DeviceType::Ethernet)
        .filter_map(|device| {
            Some(Card {
                path: OwnedObjectPath::try_from(device.path.as_str()).ok()?,
                interface: device.interface,
            })
        })
        .collect();
    cards.sort_by(|a, b| a.interface.cmp(&b.interface));

    let connections = saved?
        .iter()
        .map(|connection| conn(connection, active.contains(&connection.uuid)))
        .collect();

    Ok(Snapshot { cards, connections })
}

fn conn(connection: &SavedConnection, active: bool) -> Conn {
    let controller = backend::controller_of(connection);
    let kind = match connection.connection_type.as_str() {
        "802-3-ethernet" if controller.is_some() => Kind::Port,
        "802-3-ethernet" => Kind::Ethernet,
        "bridge" => Kind::Bridge,
        "vlan" => Kind::Vlan,
        "802-11-wireless" => Kind::Wifi,
        "vpn" => Kind::Vpn,
        "wireguard" => Kind::WireGuard,
        _ => Kind::Other,
    };

    let needs_user = kind == Kind::Vpn && {
        let service = connection
            .get_property(Property::<String>::new("vpn", "service-type"))
            .unwrap_or_default();
        let data = connection
            .get_property(Property::<nmrs::raw::zvariant::OwnedValue>::new(
                "vpn", "data",
            ))
            .and_then(|data| HashMap::<String, String>::try_from(data).ok())
            .unwrap_or_default();
        vpn_needs_user(&service, &data)
    };

    Conn {
        uuid: Arc::from(connection.uuid.as_str()),
        path: connection.path.clone(),
        id: connection.id.clone(),
        kind,
        interface: connection.interface_name.clone(),
        controller,
        user_data: backend::user_data(connection),
        autoconnect: connection.autoconnect,
        secondaries: connection
            .get_property(Property::<Vec<String>>::new("connection", "secondaries"))
            .unwrap_or_default(),
        needs_user,
        active,
    }
}

/// OpenConnect always signs in; another plugin needs its user when a secret is agent-owned
/// (flag 1, kept in the session's keyring) or not saved (flag 2), which also holds a profile's
/// network down until someone has logged in and answered.
fn vpn_needs_user(service: &str, data: &HashMap<String, String>) -> bool {
    service == OPENCONNECT
        || data.iter().any(|(key, value)| {
            key.ends_with("-flags")
                && value
                    .trim()
                    .parse::<u32>()
                    .is_ok_and(|flags| flags & 3 != 0)
        })
}

/// Where the profile's VPN rides: every connection of the profile that carries traffic, Wi-Fi
/// networks included, since they belong to every profile.
fn carries_vpn(conn: &Conn, profile: &str) -> bool {
    matches!(conn.kind, Kind::Ethernet | Kind::Bridge | Kind::Wifi)
        && conn.profile().is_none_or(|id| id == profile)
}

/// One connection's settings to write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub autoconnect: Option<bool>,
    pub secondaries: Option<Vec<String>>,
    pub user_data: Option<HashMap<String, String>>,
}

impl Change {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The VPNs the profiles keep on, before and after an edit: the ones whose place in other
/// connections the profiles manage.
pub fn managed_vpns(before: &Profiles, after: &Profiles) -> HashSet<String> {
    before
        .list
        .iter()
        .chain(&after.list)
        .filter_map(|profile| profile.vpn.clone())
        .collect()
}

/// What switching to `target` writes, or with `None` what leaving the profiles behind writes.
///
/// Autoconnect follows the profile marks. A plugin VPN of the target goes into
/// `connection.secondaries` of what carries it and the managed VPNs leave everything else; a
/// WireGuard connection cannot be a secondary, so a managed one autoconnects instead while its
/// profile is on.
pub fn changes(
    snapshot: &Snapshot,
    managed: &HashSet<String>,
    target: Option<&str>,
    vpn: Option<&str>,
) -> Vec<(Arc<str>, Change)> {
    let vpn = vpn.and_then(|uuid| snapshot.get(uuid));

    snapshot
        .connections
        .iter()
        .filter_map(|conn| {
            let mut change = Change::default();

            let autoconnect = match (target, conn.profile()) {
                (Some(target), Some(profile)) => Some(profile == target),
                (Some(_), None)
                    if conn.kind == Kind::WireGuard && managed.contains(&*conn.uuid) =>
                {
                    Some(vpn.is_some_and(|vpn| vpn.uuid == conn.uuid))
                }
                _ => None,
            };
            change.autoconnect = autoconnect.filter(|on| *on != conn.autoconnect);

            let mut secondaries: Vec<String> = conn
                .secondaries
                .iter()
                .filter(|uuid| !managed.contains(*uuid))
                .cloned()
                .collect();
            if let (Some(target), Some(vpn)) = (target, vpn)
                && vpn.kind == Kind::Vpn
                && carries_vpn(conn, target)
            {
                secondaries.push(vpn.uuid.to_string());
            }
            if secondaries != conn.secondaries {
                change.secondaries = Some(secondaries);
            }

            (!change.is_empty()).then(|| (conn.uuid.clone(), change))
        })
        .collect()
}

/// The marks that give every unmarked wired connection, bridge, port and VLAN to the first
/// profile: the network stays as it is.
pub fn adoption(snapshot: &Snapshot, profile: &str) -> Vec<(Arc<str>, Change)> {
    snapshot
        .connections
        .iter()
        .filter(|conn| conn.kind.profiled() && conn.profile().is_none())
        .map(|conn| {
            let mut data = conn.user_data.clone();
            data.insert(PROFILE_KEY.to_owned(), profile.to_owned());
            (
                conn.uuid.clone(),
                Change {
                    user_data: Some(data),
                    ..Change::default()
                },
            )
        })
        .collect()
}

/// The marks removed once the last profile is gone: its connections belong to nobody again.
pub fn release(snapshot: &Snapshot) -> Vec<(Arc<str>, Change)> {
    snapshot
        .connections
        .iter()
        .filter(|conn| conn.profile().is_some())
        .map(|conn| {
            let mut data = conn.user_data.clone();
            data.remove(PROFILE_KEY);
            (
                conn.uuid.clone(),
                Change {
                    user_data: Some(data),
                    ..Change::default()
                },
            )
        })
        .collect()
}

/// Writes the changes, one connection at a time; the rest still go when one fails.
pub async fn write(nm: &NetworkManager, changes: Vec<(Arc<str>, Change)>) -> Result<(), Error> {
    let mut failure = None;

    for (uuid, change) in changes {
        let mut overlay = RawSettings::new();
        if let Some(secondaries) = change.secondaries {
            overlay.insert(
                "connection".to_owned(),
                section([("secondaries", Value::from(secondaries))])?,
            );
        }
        if let Some(data) = change.user_data {
            overlay.insert(
                "user".to_owned(),
                HashMap::from([("data".to_owned(), store::owned_data(data)?)]),
            );
        }

        let mut patch = SettingsPatch::default();
        patch.autoconnect = change.autoconnect;
        patch.raw_overlay = (!overlay.is_empty()).then_some(overlay);

        if let Err(why) = nm.update_saved_connection(&uuid, patch).await {
            tracing::error!(%why, %uuid, "failed to update a connection for the network profile");
            failure.get_or_insert(Error::from(why));
        }
    }

    failure.map_or(Ok(()), Err)
}

/// Brings the network onto `target`: what belongs to other profiles goes down, each card comes
/// up on the profile's connection for it, and the profile's VPN comes up.
pub async fn bring_up(
    nm: &NetworkManager,
    snapshot: &Snapshot,
    managed: &HashSet<String>,
    target: &str,
    vpn: Option<&str>,
) {
    for conn in snapshot.connections.iter().filter(|conn| conn.active) {
        let foreign = conn.profile().is_some_and(|profile| profile != target);
        let other_vpn = managed.contains(&*conn.uuid) && vpn != Some(&*conn.uuid);
        if (foreign || other_vpn)
            && let Err(why) = backend::deactivate(nm, &conn.uuid).await
        {
            tracing::warn!(%why, id = conn.id, "failed to take a connection down");
        }
    }

    let own: Vec<&Conn> = snapshot.of_profile(target).collect();
    let mut base_started = false;

    // An unbound connection serves one card at a time.
    let mut taken: HashSet<&str> = HashSet::new();

    for card in &snapshot.cards {
        // A bridge port outranks a connection bound to the card, as its autoconnect priority
        // does, and that outranks an unbound one.
        let pick = own
            .iter()
            .filter(|conn| matches!(conn.kind, Kind::Port | Kind::Ethernet))
            .filter(|conn| match conn.interface.as_deref() {
                Some(interface) => interface == card.interface,
                None => conn.kind == Kind::Ethernet && !taken.contains(&*conn.uuid),
            })
            .max_by_key(|conn| (conn.kind == Kind::Port, conn.interface.is_some()));
        let Some(conn) = pick else {
            continue;
        };
        if conn.interface.is_none() {
            taken.insert(&conn.uuid);
        }
        if conn.active {
            continue;
        }

        match backend::activate(nm, conn.path.clone(), Some(card.path.clone())).await {
            Ok(()) => base_started = true,
            // An unplugged card has nothing to bring up.
            Err(why) => tracing::warn!(%why, card = card.interface, "failed to bring a card up"),
        }
    }

    // Bridges without a port of this profile and VLANs come up on their own device.
    for conn in own.iter().filter(|conn| !conn.active) {
        let standalone = match conn.kind {
            Kind::Vlan => true,
            Kind::Bridge => !own.iter().any(|port| {
                port.kind == Kind::Port
                    && port.controller.as_deref().is_some_and(|controller| {
                        controller == &*conn.uuid || Some(controller) == conn.interface.as_deref()
                    })
            }),
            _ => false,
        };
        if standalone && let Err(why) = backend::activate(nm, conn.path.clone(), None).await {
            tracing::warn!(%why, id = conn.id, "failed to bring a link up");
        }
    }

    // A plugin VPN comes up as a secondary of a connection started above; otherwise, and for
    // WireGuard, it is started here.
    let Some(vpn) = vpn.and_then(|uuid| snapshot.get(uuid)) else {
        return;
    };
    if vpn.active || (vpn.kind == Kind::Vpn && base_started) {
        return;
    }
    if let Err(why) = backend::activate(nm, vpn.path.clone(), None).await {
        tracing::warn!(%why, id = vpn.id, "failed to bring the profile's VPN up");
    }
}

/// A DHCP connection on each wired card for a new profile, off until the profile is.
pub async fn create_connections(
    nm: &NetworkManager,
    cards: &[Card],
    profile: &str,
    name: &str,
) -> Result<(), Error> {
    for card in cards {
        let mut settings = RawSettings::from([
            (
                "connection".to_owned(),
                section([
                    ("type", Value::from("802-3-ethernet")),
                    ("id", Value::from(format!("{name}: {}", card.interface))),
                    ("uuid", Value::from(uuid::Uuid::new_v4().to_string())),
                    ("interface-name", Value::from(card.interface.as_str())),
                    ("autoconnect", Value::from(false)),
                ])?,
            ),
            ("802-3-ethernet".to_owned(), HashMap::new()),
            (
                "ipv4".to_owned(),
                section([("method", Value::from("auto"))])?,
            ),
            (
                "ipv6".to_owned(),
                section([("method", Value::from("auto"))])?,
            ),
        ]);
        store::set_mark(&mut settings, profile)?;
        backend::add_connection(nm, &settings).await?;
    }

    Ok(())
}

/// Deletes the connections only this profile has.
pub async fn delete_connections(
    nm: &NetworkManager,
    snapshot: &Snapshot,
    profile: &str,
) -> Result<(), Error> {
    for conn in snapshot.of_profile(profile) {
        backend::delete_connection(nm, &conn.path).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::store::Profile;
    use super::*;

    fn conn(uuid: &str, kind: Kind, profile: Option<&str>) -> Conn {
        Conn {
            uuid: Arc::from(uuid),
            path: OwnedObjectPath::try_from("/x").unwrap(),
            id: uuid.to_owned(),
            kind,
            interface: None,
            controller: None,
            user_data: profile
                .map(|profile| HashMap::from([(PROFILE_KEY.to_owned(), profile.to_owned())]))
                .unwrap_or_default(),
            autoconnect: true,
            secondaries: Vec::new(),
            needs_user: false,
            active: false,
        }
    }

    fn profiles(vpns: &[(&str, Option<&str>)]) -> Profiles {
        Profiles {
            list: vpns
                .iter()
                .map(|(id, vpn)| Profile {
                    id: (*id).to_owned(),
                    name: (*id).to_owned(),
                    vpn: vpn.map(str::to_owned),
                })
                .collect(),
            active: None,
        }
    }

    fn find<'a>(changes: &'a [(Arc<str>, Change)], uuid: &str) -> Option<&'a Change> {
        changes
            .iter()
            .find(|(id, _)| &**id == uuid)
            .map(|(_, change)| change)
    }

    #[test]
    fn switching_follows_the_marks_and_rides_the_vpn() {
        let mut other = conn("work-eth", Kind::Ethernet, Some("work"));
        other.autoconnect = false;
        let mut home_eth = conn("home-eth", Kind::Ethernet, Some("home"));
        home_eth.secondaries = vec!["old-vpn".to_owned(), "keep".to_owned()];
        let snapshot = Snapshot {
            cards: Vec::new(),
            connections: vec![
                home_eth,
                other,
                conn("home-vlan", Kind::Vlan, Some("home")),
                conn("cafe", Kind::Wifi, None),
                conn("vpn", Kind::Vpn, None),
                conn("old-vpn", Kind::Vpn, None),
                conn("port", Kind::Port, Some("work")),
            ],
        };
        let before = profiles(&[("home", Some("old-vpn")), ("work", None)]);
        let after = profiles(&[("home", Some("vpn")), ("work", None)]);
        let managed = managed_vpns(&before, &after);

        let changes = changes(&snapshot, &managed, Some("home"), Some("vpn"));

        let home = find(&changes, "home-eth").unwrap();
        assert_eq!(home.autoconnect, None);
        assert_eq!(
            home.secondaries.as_deref(),
            Some(&["keep".to_owned(), "vpn".to_owned()][..])
        );
        assert_eq!(
            find(&changes, "cafe").unwrap().secondaries.as_deref(),
            Some(&["vpn".to_owned()][..])
        );
        // A VLAN does not carry the VPN; the other profile's connections stay off.
        assert!(find(&changes, "home-vlan").is_none());
        assert!(find(&changes, "work-eth").is_none());
        assert_eq!(find(&changes, "port").unwrap().autoconnect, Some(false));
        assert!(find(&changes, "vpn").is_none());
    }

    #[test]
    fn a_wireguard_vpn_autoconnects_while_its_profile_is_on() {
        let mut wg_home = conn("wg-home", Kind::WireGuard, None);
        wg_home.autoconnect = false;
        let snapshot = Snapshot {
            cards: Vec::new(),
            connections: vec![
                wg_home,
                conn("wg-work", Kind::WireGuard, None),
                conn("wg-free", Kind::WireGuard, None),
                conn("wifi", Kind::Wifi, None),
            ],
        };
        let list = profiles(&[("home", Some("wg-home")), ("work", Some("wg-work"))]);
        let managed = managed_vpns(&list, &list);

        let changes = changes(&snapshot, &managed, Some("home"), Some("wg-home"));

        assert_eq!(find(&changes, "wg-home").unwrap().autoconnect, Some(true));
        assert_eq!(find(&changes, "wg-work").unwrap().autoconnect, Some(false));
        assert!(find(&changes, "wg-free").is_none());
        // WireGuard is never a secondary.
        assert!(find(&changes, "wifi").is_none());
    }

    #[test]
    fn leaving_the_profiles_takes_their_vpn_out() {
        let mut wifi = conn("wifi", Kind::Wifi, None);
        wifi.secondaries = vec!["vpn".to_owned()];
        let snapshot = Snapshot {
            cards: Vec::new(),
            connections: vec![wifi, conn("eth", Kind::Ethernet, Some("home"))],
        };
        let list = profiles(&[("home", Some("vpn"))]);
        let managed = managed_vpns(&list, &Profiles::default());

        let changes = changes(&snapshot, &managed, None, None);
        assert_eq!(
            find(&changes, "wifi").unwrap().secondaries.as_deref(),
            Some(&[][..])
        );
        assert!(find(&changes, "eth").is_none());

        let release = release(&snapshot);
        assert_eq!(release.len(), 1);
        assert!(
            !find(&release, "eth")
                .unwrap()
                .user_data
                .as_ref()
                .unwrap()
                .contains_key(PROFILE_KEY)
        );
    }

    #[test]
    fn the_first_profile_takes_the_wired_side() {
        let mut bridge = conn("br", Kind::Bridge, None);
        bridge
            .user_data
            .insert("fun.wmde.bridge-source".to_owned(), "x".to_owned());
        let snapshot = Snapshot {
            cards: Vec::new(),
            connections: vec![
                bridge,
                conn("eth", Kind::Ethernet, None),
                conn("wifi", Kind::Wifi, None),
                conn("vpn", Kind::Vpn, None),
                conn("wg", Kind::WireGuard, None),
            ],
        };

        let adoption = adoption(&snapshot, "home");
        assert_eq!(adoption.len(), 2);
        let data = find(&adoption, "br").unwrap().user_data.as_ref().unwrap();
        assert_eq!(data[PROFILE_KEY], "home");
        assert_eq!(data["fun.wmde.bridge-source"], "x");
    }

    #[test]
    fn vpns_that_need_their_user() {
        let data = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let l2tp = "org.freedesktop.NetworkManager.l2tp";
        assert!(!vpn_needs_user(
            l2tp,
            &data(&[
                ("password-flags", "0"),
                ("ipsec-psk-flags", "0"),
                ("user-certpass-flags", "4")
            ])
        ));
        assert!(vpn_needs_user(l2tp, &data(&[("password-flags", "2")])));
        assert!(vpn_needs_user(l2tp, &data(&[("password-flags", "1")])));
        assert!(vpn_needs_user(OPENCONNECT, &HashMap::new()));
    }
}
