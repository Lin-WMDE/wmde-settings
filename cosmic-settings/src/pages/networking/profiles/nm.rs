// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: NetworkManager side of the network profiles.
//!
//! A profile owns the wired connections, bridges, their ports and VLANs that carry its mark in
//! `user.data`; everything else - Wi-Fi networks, VPNs, connections made by other tools -
//! belongs to every profile. Switching turns autoconnect on for the profile's own connections
//! and off for the other profiles', and brings each card up on the profile's connection.
//!
//! A profile that lets traffic out only through its VPN keeps a dummy connection, the guard,
//! whose routing rules send everything but the local network into the VPN's routing table and
//! refuse it while that table is empty. Carriers are not touched: the rules stand before the
//! main table, whatever network the computer is on.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use nmrs::models::Property;
use nmrs::raw::zvariant::{OwnedObjectPath, OwnedValue, Value};
use nmrs::{NetworkManager, SavedConnection, SettingsPatch};

use super::super::backend::{self, Error, RawSettings, section};
use super::store::{self, PROFILE_KEY, Profiles};

const OPENCONNECT: &str = "org.freedesktop.NetworkManager.openconnect";

/// `user.data` key that marks the guard connection.
pub const GUARD_KEY: &str = "fun.wmde.vpn-only";
const GUARD_INTERFACE: &str = "wmde-vpnonly";

/// The routing table of the profile's VPN while the guard is up.
pub const VPN_TABLE: u32 = 0x574d;
/// The fwmark of the packets WireGuard itself sends to its peer, which go around the VPN.
pub const WIREGUARD_FWMARK: u32 = 0x574d;
const MAIN_TABLE: u32 = 254;
/// The guard's rules take priorities from here up, all before the main table's 32766.
const GUARD_PRIORITY: u32 = 22300;
const FR_ACT_UNREACHABLE: u8 = 7;

/// An address range: the network and its prefix length.
type Net = (&'static str, u8);

/// The local network: private and link-local addresses, reached without the default route.
const LOCAL_V4: [Net; 4] = [
    ("10.0.0.0", 8),
    ("172.16.0.0", 12),
    ("192.168.0.0", 16),
    ("169.254.0.0", 16),
];
const LOCAL_V6: [Net; 2] = [("fc00::", 7), ("fe80::", 10)];
/// Multicast and broadcast stay on the local network on their own.
const LINK_V4: [Net; 2] = [("224.0.0.0", 4), ("255.255.255.255", 32)];
const LINK_V6: [Net; 1] = [("ff00::", 8)];

/// `vpn.data` keys that name the server of a VPN plugin.
const SERVER_KEYS: [&str; 5] = ["remote", "gateway", "address", "right", "IPSec gateway"];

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
    /// The dummy connection that holds the rules of "only through the VPN".
    Guard,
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
    /// The hosts a VPN plugin connects to.
    pub servers: Vec<String>,
    /// `ipv4.route-table`.
    pub route_table: u32,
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

    /// The guard connections; there is one at most unless someone copied it.
    pub fn guards(&self) -> impl Iterator<Item = &Conn> {
        self.connections
            .iter()
            .filter(|conn| conn.kind == Kind::Guard)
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
    let user_data = backend::user_data(connection);
    let kind = match connection.connection_type.as_str() {
        "802-3-ethernet" if controller.is_some() => Kind::Port,
        "802-3-ethernet" => Kind::Ethernet,
        "bridge" => Kind::Bridge,
        "vlan" => Kind::Vlan,
        "802-11-wireless" => Kind::Wifi,
        "vpn" => Kind::Vpn,
        "wireguard" => Kind::WireGuard,
        "dummy" if user_data.contains_key(GUARD_KEY) => Kind::Guard,
        _ => Kind::Other,
    };

    let (needs_user, servers) = if kind == Kind::Vpn {
        let service = connection
            .get_property(Property::<String>::new("vpn", "service-type"))
            .unwrap_or_default();
        let data = connection
            .get_property(Property::<nmrs::raw::zvariant::OwnedValue>::new(
                "vpn", "data",
            ))
            .and_then(|data| HashMap::<String, String>::try_from(data).ok())
            .unwrap_or_default();
        (vpn_needs_user(&service, &data), server_hosts(&data))
    } else {
        (false, Vec::new())
    };

    Conn {
        uuid: Arc::from(connection.uuid.as_str()),
        path: connection.path.clone(),
        id: connection.id.clone(),
        kind,
        interface: connection.interface_name.clone(),
        controller,
        user_data,
        autoconnect: connection.autoconnect,
        secondaries: connection
            .get_property(Property::<Vec<String>>::new("connection", "secondaries"))
            .unwrap_or_default(),
        needs_user,
        servers,
        route_table: connection
            .get_property(Property::<u32>::new("ipv4", "route-table"))
            .unwrap_or_default(),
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

/// The server hosts named in a VPN plugin's data: a host, an address, a `host:port`, an URL, or
/// OpenVPN's list of them.
fn server_hosts(data: &HashMap<String, String>) -> Vec<String> {
    let mut hosts: Vec<String> = SERVER_KEYS
        .iter()
        .filter_map(|key| data.get(*key))
        .flat_map(|value| value.split(|c: char| c == ',' || c.is_whitespace()))
        .filter_map(host_of)
        .collect();
    hosts.dedup();
    hosts
}

fn host_of(item: &str) -> Option<String> {
    let item = item.trim();
    // OpenVPN may list a port or a protocol as a word of its own.
    if item.is_empty()
        || item.parse::<u16>().is_ok()
        || matches!(
            item,
            "udp" | "tcp" | "udp4" | "udp6" | "tcp4" | "tcp6" | "tcp-client"
        )
    {
        return None;
    }
    let item = item.split_once("://").map_or(item, |(_, rest)| rest);
    let host = if let Some(rest) = item.strip_prefix('[') {
        rest.split(']').next()?
    } else if item.parse::<IpAddr>().is_ok() {
        item
    } else {
        item.split(['/', ':']).next()?
    };
    (!host.is_empty()).then(|| host.to_owned())
}

/// The addresses the hosts resolve to now; a host that does not resolve is left out.
pub async fn resolve(hosts: &[String]) -> Vec<IpAddr> {
    let mut addresses = Vec::new();
    for host in hosts {
        match tokio::net::lookup_host((host.as_str(), 0)).await {
            Ok(found) => {
                for address in found.map(|socket| socket.ip()) {
                    if !addresses.contains(&address) {
                        addresses.push(address);
                    }
                }
            }
            Err(why) => tracing::warn!(%why, host, "failed to resolve a VPN server"),
        }
    }
    addresses
}

/// One routing rule of the guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub priority: u32,
    pub to: Option<(IpAddr, u8)>,
    /// The table to look up; `None` refuses the packet as unreachable.
    pub table: Option<u32>,
    /// The default route of the table does not count.
    pub suppress_default: bool,
    pub fwmark: Option<u32>,
}

impl Rule {
    fn lookup(priority: u32, to: Option<(IpAddr, u8)>, table: u32) -> Self {
        Self {
            priority,
            to,
            table: Some(table),
            suppress_default: false,
            fwmark: None,
        }
    }
}

/// The guard's rules for one address family, in the order they apply: the local network, the
/// VPN's own packets to its server, the VPN, and nothing else.
pub fn guard_rules(v6: bool, wireguard: bool, servers: &[IpAddr]) -> Vec<Rule> {
    let net = |(address, len): &Net| Some((address.parse::<IpAddr>().ok()?, *len));
    let (local, link): (&[Net], &[Net]) = if v6 {
        (&LOCAL_V6, &LINK_V6)
    } else {
        (&LOCAL_V4, &LINK_V4)
    };

    let mut rules: Vec<Rule> = local
        .iter()
        .filter_map(net)
        .map(|to| Rule {
            suppress_default: true,
            ..Rule::lookup(GUARD_PRIORITY, Some(to), MAIN_TABLE)
        })
        .collect();
    rules.extend(
        link.iter()
            .filter_map(net)
            .map(|to| Rule::lookup(GUARD_PRIORITY + 1, Some(to), MAIN_TABLE)),
    );
    if wireguard {
        rules.push(Rule {
            fwmark: Some(WIREGUARD_FWMARK),
            ..Rule::lookup(GUARD_PRIORITY + 2, None, MAIN_TABLE)
        });
    }
    rules.extend(
        servers
            .iter()
            .filter(|address| address.is_ipv6() == v6)
            .map(|address| {
                let len = if v6 { 128 } else { 32 };
                Rule::lookup(GUARD_PRIORITY + 3, Some((*address, len)), MAIN_TABLE)
            }),
    );
    rules.push(Rule::lookup(GUARD_PRIORITY + 4, None, VPN_TABLE));
    rules.push(Rule {
        priority: GUARD_PRIORITY + 5,
        to: None,
        table: None,
        suppress_default: false,
        fwmark: None,
    });
    rules
}

/// The rules as NetworkManager takes them in `ipv4.routing-rules` and `ipv6.routing-rules`.
fn rules_value(v6: bool, rules: &[Rule]) -> Result<OwnedValue, Error> {
    let rules: Vec<HashMap<String, Value<'static>>> = rules
        .iter()
        .map(|rule| {
            let mut dict = HashMap::from([
                (
                    "family".to_owned(),
                    Value::from(if v6 { 10i32 } else { 2i32 }),
                ),
                ("priority".to_owned(), Value::from(rule.priority)),
            ]);
            if let Some((address, len)) = rule.to {
                dict.insert("to".to_owned(), Value::from(address.to_string()));
                dict.insert("to-len".to_owned(), Value::from(len));
            }
            match rule.table {
                Some(table) => {
                    dict.insert("table".to_owned(), Value::from(table));
                }
                None => {
                    dict.insert("action".to_owned(), Value::from(FR_ACT_UNREACHABLE));
                }
            }
            if rule.suppress_default {
                dict.insert("suppress-prefixlength".to_owned(), Value::from(0i32));
            }
            if let Some(fwmark) = rule.fwmark {
                dict.insert("fwmark".to_owned(), Value::from(fwmark));
                dict.insert("fwmask".to_owned(), Value::from(u32::MAX));
            }
            dict
        })
        .collect();
    backend::owned(Value::from(rules))
}

/// The guard's rules for both families.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guard {
    pub v4: Vec<Rule>,
    pub v6: Vec<Rule>,
}

impl Guard {
    pub fn new(wireguard: bool, servers: &[IpAddr]) -> Self {
        Self {
            v4: guard_rules(false, wireguard, servers),
            v6: guard_rules(true, wireguard, servers),
        }
    }

    /// The `ipv4` and `ipv6` sections with the rules; the guard takes no addresses.
    fn sections(&self) -> Result<RawSettings, Error> {
        let family = |v6: bool, rules: &[Rule]| -> Result<_, Error> {
            let mut section = section([("method", Value::from("disabled"))])?;
            section.insert("routing-rules".to_owned(), rules_value(v6, rules)?);
            Ok(section)
        };
        Ok(RawSettings::from([
            ("ipv4".to_owned(), family(false, &self.v4)?),
            ("ipv6".to_owned(), family(true, &self.v6)?),
        ]))
    }
}

/// Puts the guard up with these rules, or takes it away with `None`.
pub async fn sync_guard(
    nm: &NetworkManager,
    snapshot: &Snapshot,
    guard: Option<&Guard>,
    name: &str,
) -> Result<(), Error> {
    let mut existing = snapshot.guards();
    let first = existing.next();
    for extra in existing {
        backend::delete_connection(nm, &extra.path).await?;
    }

    match (guard, first) {
        (None, None) => Ok(()),
        (None, Some(conn)) => backend::delete_connection(nm, &conn.path).await,
        (Some(guard), Some(conn)) => {
            let mut patch = SettingsPatch::default();
            patch.raw_overlay = Some(guard.sections()?);
            nm.update_saved_connection(&conn.uuid, patch).await?;
            if conn.active {
                backend::reapply(nm, GUARD_INTERFACE).await
            } else {
                backend::activate(nm, conn.path.clone(), None).await
            }
        }
        (Some(guard), None) => {
            let mut settings = guard.sections()?;
            settings.insert(
                "connection".to_owned(),
                section([
                    ("type", Value::from("dummy")),
                    ("id", Value::from(name)),
                    ("uuid", Value::from(uuid::Uuid::new_v4().to_string())),
                    ("interface-name", Value::from(GUARD_INTERFACE)),
                    ("autoconnect", Value::from(true)),
                ])?,
            );
            settings.insert("dummy".to_owned(), HashMap::new());
            settings.insert(
                "user".to_owned(),
                HashMap::from([(
                    "data".to_owned(),
                    store::owned_data(HashMap::from([(GUARD_KEY.to_owned(), "1".to_owned())]))?,
                )]),
            );
            let path = backend::add_connection(nm, &settings).await?;
            backend::activate(nm, path, None).await
        }
    }
}

/// One connection's settings to write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub autoconnect: Option<bool>,
    pub secondaries: Option<Vec<String>>,
    pub user_data: Option<HashMap<String, String>>,
    pub routing: Option<VpnRouting>,
}

/// Where a VPN puts its routes: into the guard's table, or back where they go by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VpnRouting {
    pub guarded: bool,
    pub wireguard: bool,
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
/// Autoconnect follows the profile marks. A managed WireGuard connection autoconnects while its
/// profile is on; a plugin VPN cannot autoconnect, and the settings daemon keeps it up. The
/// managed VPNs leave `connection.secondaries` of everything: a secondary that fails takes its
/// carrier down with it. With `vpn_only` the target's VPN routes into the guard's table, and
/// every other VPN that did goes back to the default.
pub fn changes(
    snapshot: &Snapshot,
    managed: &HashSet<String>,
    target: Option<&str>,
    vpn: Option<&str>,
    vpn_only: bool,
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

            let secondaries: Vec<String> = conn
                .secondaries
                .iter()
                .filter(|uuid| !managed.contains(*uuid))
                .cloned()
                .collect();
            if secondaries != conn.secondaries {
                change.secondaries = Some(secondaries);
            }

            if matches!(conn.kind, Kind::Vpn | Kind::WireGuard) {
                let guarded =
                    vpn_only && target.is_some() && vpn.is_some_and(|vpn| vpn.uuid == conn.uuid);
                if guarded != (conn.route_table == VPN_TABLE) {
                    change.routing = Some(VpnRouting {
                        guarded,
                        wireguard: conn.kind == Kind::WireGuard,
                    });
                }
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
        if let Some(routing) = change.routing {
            let table = if routing.guarded { VPN_TABLE } else { 0 };
            for family in ["ipv4", "ipv6"] {
                overlay.insert(
                    family.to_owned(),
                    section([("route-table", Value::from(table))])?,
                );
            }
            if routing.wireguard {
                // Its default route goes into the table as it is, not into one of its own.
                let (fwmark, auto) = if routing.guarded {
                    (WIREGUARD_FWMARK, 0i32)
                } else {
                    (0, -1i32)
                };
                overlay.insert(
                    "wireguard".to_owned(),
                    section([
                        ("fwmark", Value::from(fwmark)),
                        ("ip4-auto-default-route", Value::from(auto)),
                        ("ip6-auto-default-route", Value::from(auto)),
                    ])?,
                );
            }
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
/// up on the profile's connection for it, and the profile's VPN comes up; with `restart_vpn` an
/// active one starts again to take new routing.
pub async fn bring_up(
    nm: &NetworkManager,
    snapshot: &Snapshot,
    managed: &HashSet<String>,
    target: &str,
    vpn: Option<&str>,
    restart_vpn: bool,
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

    // A plugin VPN needs a carrier that is up: after a card started above, the settings daemon
    // brings it up once the card is.
    let Some(vpn) = vpn.and_then(|uuid| snapshot.get(uuid)) else {
        return;
    };
    if vpn.active {
        if !restart_vpn {
            return;
        }
        if let Err(why) = backend::deactivate(nm, &vpn.uuid).await {
            tracing::warn!(%why, id = vpn.id, "failed to take the profile's VPN down");
        }
        wait_down(nm, &vpn.uuid).await;
    } else if vpn.kind == Kind::Vpn && base_started {
        return;
    }
    if let Err(why) = backend::activate(nm, vpn.path.clone(), None).await {
        tracing::warn!(%why, id = vpn.id, "failed to bring the profile's VPN up");
    }
}

/// Waits a little for a connection to go down before it starts again.
async fn wait_down(nm: &NetworkManager, uuid: &str) {
    for _ in 0..50 {
        match backend::active_uuids(nm).await {
            Ok(active) if active.contains(uuid) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            _ => return,
        }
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
            servers: Vec::new(),
            route_table: 0,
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
                    vpn_only: false,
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
    fn switching_follows_the_marks_and_frees_the_carriers() {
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

        let changes = changes(&snapshot, &managed, Some("home"), Some("vpn"), false);

        // A managed VPN leaves the secondaries; another one stays.
        let home = find(&changes, "home-eth").unwrap();
        assert_eq!(home.autoconnect, None);
        assert_eq!(home.secondaries.as_deref(), Some(&["keep".to_owned()][..]));
        assert!(find(&changes, "cafe").is_none());
        // The other profile's connections stay off.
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

        let changes = changes(&snapshot, &managed, Some("home"), Some("wg-home"), false);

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

        let changes = changes(&snapshot, &managed, None, None, false);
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
    fn only_the_vpn_of_a_guarded_profile_routes_into_the_table() {
        let mut old = conn("old-wg", Kind::WireGuard, None);
        old.route_table = VPN_TABLE;
        let mut custom = conn("custom", Kind::Vpn, None);
        custom.route_table = 77;
        let snapshot = Snapshot {
            cards: Vec::new(),
            connections: vec![conn("vpn", Kind::Vpn, None), old, custom],
        };
        let list = profiles(&[("home", Some("vpn")), ("work", Some("old-wg"))]);
        let managed = managed_vpns(&list, &list);

        let on = changes(&snapshot, &managed, Some("home"), Some("vpn"), true);
        assert_eq!(
            find(&on, "vpn").unwrap().routing,
            Some(VpnRouting {
                guarded: true,
                wireguard: false
            })
        );
        assert_eq!(
            find(&on, "old-wg").unwrap().routing,
            Some(VpnRouting {
                guarded: false,
                wireguard: true
            })
        );
        // A table set by someone else is theirs.
        assert!(find(&on, "custom").is_none());

        let off = changes(&snapshot, &managed, Some("home"), Some("vpn"), false);
        assert!(find(&off, "vpn").is_none_or(|change| change.routing.is_none()));
    }

    #[test]
    fn the_guard_lets_out_the_local_network_and_the_vpn_alone() {
        let server: IpAddr = "203.0.113.7".parse().unwrap();
        let server6: IpAddr = "2001:db8::7".parse().unwrap();

        let v4 = guard_rules(false, false, &[server, server6]);
        // Each rule stands before the main table, and in order.
        assert!(
            v4.windows(2)
                .all(|pair| pair[0].priority <= pair[1].priority)
        );
        assert!(v4.iter().all(|rule| rule.priority < 32766));

        let local: Vec<_> = v4.iter().filter(|rule| rule.suppress_default).collect();
        assert_eq!(local.len(), LOCAL_V4.len());
        assert!(local.iter().all(|rule| rule.table == Some(MAIN_TABLE)));
        assert!(v4.iter().all(|rule| rule.fwmark.is_none()));
        assert!(v4.contains(&Rule::lookup(
            GUARD_PRIORITY + 3,
            Some((server, 32)),
            MAIN_TABLE
        )));
        assert!(
            !v4.iter()
                .any(|rule| rule.to.is_some_and(|(to, _)| to == server6))
        );

        let last = &v4[v4.len() - 2..];
        assert_eq!(last[0], Rule::lookup(GUARD_PRIORITY + 4, None, VPN_TABLE));
        assert_eq!(last[1].table, None);
        assert_eq!(last[1].to, None);

        let v6 = guard_rules(true, true, &[server, server6]);
        assert!(v6.contains(&Rule::lookup(
            GUARD_PRIORITY + 3,
            Some((server6, 128)),
            MAIN_TABLE
        )));
        assert!(v6.iter().any(|rule| rule.fwmark == Some(WIREGUARD_FWMARK)
            && rule.table == Some(MAIN_TABLE)));
        assert_eq!(v6.last().unwrap().table, None);
    }

    #[test]
    fn server_hosts_of_vpn_plugins() {
        let data = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        assert_eq!(
            server_hosts(&data(&[(
                "remote",
                "a.example.com:1194:udp, 198.51.100.2 b.example.com"
            )])),
            ["a.example.com", "198.51.100.2", "b.example.com"]
        );
        assert_eq!(
            server_hosts(&data(&[("remote", "vpn.example.com 1194 udp")])),
            ["vpn.example.com"]
        );
        assert_eq!(
            server_hosts(&data(&[("gateway", "https://vpn.example.com:8443/group")])),
            ["vpn.example.com"]
        );
        assert_eq!(
            server_hosts(&data(&[("gateway", "[2001:db8::1]:443")])),
            ["2001:db8::1"]
        );
        assert_eq!(
            server_hosts(&data(&[("address", "2001:db8::2")])),
            ["2001:db8::2"]
        );
        assert_eq!(
            server_hosts(&data(&[("IPSec gateway", "ipsec.example.com")])),
            ["ipsec.example.com"]
        );
        assert!(server_hosts(&data(&[("password-flags", "0")])).is_empty());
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
