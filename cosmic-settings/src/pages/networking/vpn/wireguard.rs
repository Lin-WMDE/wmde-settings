// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: editing and creating WireGuard connections without nm-connection-editor.
//!
//! Keys are base64 of 32 bytes, as `wg` prints them. The private key and the preshared keys are
//! kept in `SecureString`, which prints `***SECRET***` in logs, and never go to the journal.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use cosmic::iced::Length;
use cosmic::widget::{self, icon, settings};
use cosmic::{Apply, Element, Task};
use nmrs::NetworkManager;
use nmrs::raw::zbus;
use nmrs::raw::zvariant::{OwnedObjectPath, OwnedValue, Value};
use secure_string::SecureString;
use x25519_dalek::{PublicKey, StaticSecret};

use super::super::backend::{self, RawSettings, valid_interface_name};

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const NM_SETTINGS_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const NM_ACTIVE_CONNECTION: &str = "org.freedesktop.NetworkManager.Connection.Active";

/// Keys of the `ipv4` / `ipv6` sections the dialog owns.
const IP_KEYS: [&str; 5] = ["addresses", "address-data", "gateway", "dns", "dns-data"];

/// Keys of the `wireguard` section the dialog owns; the rest (fwmark, peer routes, ...) is kept.
const WG_KEYS: [&str; 5] = [
    "private-key",
    "private-key-flags",
    "listen-port",
    "mtu",
    "peers",
];

#[derive(Clone, Debug)]
pub struct PeerForm {
    public_key: String,
    endpoint: String,
    allowed_ips: String,
    preshared_key: SecureString,
    preshared_hidden: bool,
    keepalive: String,
}

impl Default for PeerForm {
    fn default() -> Self {
        Self {
            public_key: String::new(),
            endpoint: String::new(),
            allowed_ips: String::new(),
            preshared_key: SecureString::from(String::new()),
            preshared_hidden: true,
            keepalive: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerField {
    PublicKey,
    Endpoint,
    AllowedIps,
    Keepalive,
}

/// What the dialog shows, as read from the profile or fresh.
#[derive(Clone, Debug)]
pub struct Form {
    name: String,
    interface: String,
    private_key: SecureString,
    addresses: String,
    dns: String,
    mtu: String,
    listen_port: String,
    peers: Vec<PeerForm>,
}

#[derive(Clone, Debug)]
pub enum Message {
    Loaded(Result<Box<(Arc<str>, OwnedObjectPath, Form)>, String>),
    Name(String),
    Interface(String),
    PrivateKey(SecureString),
    TogglePrivate,
    Generate,
    CopyPublic,
    Addresses(String),
    Dns(String),
    Mtu(String),
    ListenPort(String),
    Peer(usize, PeerField, String),
    PeerPreshared(usize, SecureString),
    TogglePreshared(usize),
    AddPeer,
    RemovePeer(usize),
    Save,
    Saved(Result<(), String>),
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    /// A required field is still empty: the button is off, nothing is said.
    Missing,
    Name,
    Interface,
    PrivateKey,
    Addresses,
    Dns,
    Mtu,
    ListenPort,
    NoPeers,
    PeerKey(usize),
    Endpoint(usize),
    AllowedIps(usize),
    PresharedKey(usize),
    Keepalive(usize),
}

/// A form that passed the checks, in the types the profile takes.
struct Checked {
    addresses: Vec<(IpAddr, u8)>,
    dns: Vec<IpAddr>,
    mtu: Option<u32>,
    listen_port: Option<u32>,
    peers: Vec<CheckedPeer>,
}

struct CheckedPeer {
    public_key: String,
    endpoint: Option<String>,
    allowed_ips: Vec<(IpAddr, u8)>,
    preshared_key: Option<String>,
    keepalive: Option<u32>,
}

#[derive(Debug)]
pub struct Editor {
    /// The profile being edited; `None` for a new connection.
    target: Option<(Arc<str>, OwnedObjectPath)>,
    form: Form,
    private_hidden: bool,
    loading: bool,
    saving: bool,
    error: Option<String>,
}

impl Editor {
    /// A new connection with a fresh key pair and one empty peer.
    pub fn new(interface: String) -> Self {
        Self {
            target: None,
            form: Form {
                name: interface.clone(),
                interface,
                private_key: SecureString::from(generate_private_key()),
                addresses: String::new(),
                dns: String::new(),
                mtu: String::new(),
                listen_port: String::new(),
                peers: vec![PeerForm {
                    preshared_hidden: true,
                    ..PeerForm::default()
                }],
            },
            private_hidden: true,
            loading: false,
            saving: false,
            error: None,
        }
    }

    fn loading() -> Self {
        let mut editor = Self::new(String::new());
        editor.loading = true;
        editor
    }
}

/// Opens the dialog on an existing profile.
pub fn open(nm: NetworkManager, uuid: Arc<str>) -> (Editor, Task<Message>) {
    let task = cosmic::task::future(async move {
        Message::Loaded(
            load(&nm, &uuid)
                .await
                .map(|(path, form)| Box::new((uuid, path, form))),
        )
    });
    (Editor::loading(), task)
}

/// Handles a dialog message. `editor` becomes `None` when the dialog closes; `Saved(Ok)` also
/// reaches the page, which reads its list again.
pub fn update(
    editor: &mut Option<Editor>,
    nm: Option<&NetworkManager>,
    message: Message,
) -> Task<Message> {
    let Some(state) = editor.as_mut() else {
        return Task::none();
    };
    let form = &mut state.form;

    match message {
        Message::Loaded(Ok(loaded)) => {
            let (uuid, path, form) = *loaded;
            state.target = Some((uuid, path));
            state.form = form;
            state.loading = false;
        }
        Message::Loaded(Err(why)) => {
            tracing::error!(why, "failed to read the WireGuard connection");
            state.loading = false;
            state.error = Some(fl!("wireguard-error", "load"));
        }
        Message::Name(name) => form.name = name,
        Message::Interface(interface) => form.interface = interface,
        Message::PrivateKey(key) => form.private_key = key,
        Message::TogglePrivate => state.private_hidden = !state.private_hidden,
        Message::Generate => {
            form.private_key = SecureString::from(generate_private_key());
            state.private_hidden = true;
        }
        Message::CopyPublic => {
            if let Some(public) = public_key(form.private_key.unsecure()) {
                return cosmic::iced::clipboard::write(public);
            }
        }
        Message::Addresses(text) => form.addresses = text,
        Message::Dns(text) => form.dns = text,
        Message::Mtu(text) => form.mtu = text,
        Message::ListenPort(text) => form.listen_port = text,
        Message::Peer(index, field, text) => {
            if let Some(peer) = form.peers.get_mut(index) {
                *match field {
                    PeerField::PublicKey => &mut peer.public_key,
                    PeerField::Endpoint => &mut peer.endpoint,
                    PeerField::AllowedIps => &mut peer.allowed_ips,
                    PeerField::Keepalive => &mut peer.keepalive,
                } = text;
            }
        }
        Message::PeerPreshared(index, key) => {
            if let Some(peer) = form.peers.get_mut(index) {
                peer.preshared_key = key;
            }
        }
        Message::TogglePreshared(index) => {
            if let Some(peer) = form.peers.get_mut(index) {
                peer.preshared_hidden = !peer.preshared_hidden;
            }
        }
        Message::AddPeer => form.peers.push(PeerForm {
            preshared_hidden: true,
            ..PeerForm::default()
        }),
        Message::RemovePeer(index) => {
            if index < form.peers.len() {
                form.peers.remove(index);
            }
        }

        Message::Save => {
            let (Some(nm), false, false) = (nm.cloned(), state.saving, state.loading) else {
                return Task::none();
            };
            let Ok(checked) = check(form) else {
                return Task::none();
            };

            state.saving = true;
            state.error = None;
            let form = form.clone();
            let target = state.target.clone();
            return cosmic::task::future(async move {
                Message::Saved(save(&nm, target, &form, checked).await)
            });
        }
        Message::Saved(Ok(())) | Message::Cancel => *editor = None,
        Message::Saved(Err(why)) => {
            tracing::error!(why, "failed to save the WireGuard connection");
            state.saving = false;
            state.error = Some(fl!("wireguard-error", "save"));
        }
    }

    Task::none()
}

impl Editor {
    pub fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let form = &self.form;
        let title = if self.target.is_some() || self.loading {
            fl!("wireguard-editor")
        } else {
            fl!("wireguard-editor", "new")
        };

        let mut dialog = widget::dialog()
            .title(title)
            .icon(icon::from_name("network-vpn-symbolic").size(64))
            .secondary_action(widget::button::standard(fl!("cancel")).on_press(Message::Cancel));

        if self.loading {
            return dialog.into();
        }

        let field = |text: &str, placeholder: &'static str, on_input: fn(String) -> Message| {
            widget::text_input(placeholder, text.to_owned())
                .on_input(on_input)
                .width(Length::Fixed(260.0))
        };

        let public = public_key(form.private_key.unsecure()).unwrap_or_default();
        let interface = widget::list_column()
            .add(settings::item(
                fl!("wireguard-editor", "name"),
                field(&form.name, "", Message::Name),
            ))
            .add(settings::item(
                fl!("wireguard-editor", "interface"),
                field(&form.interface, "wg0", Message::Interface),
            ))
            .add(settings::item(
                fl!("wireguard-editor", "private-key"),
                widget::text_input::secure_input(
                    "",
                    form.private_key.unsecure().to_owned(),
                    Some(Message::TogglePrivate),
                    self.private_hidden,
                )
                .on_input(|key| Message::PrivateKey(SecureString::from(key)))
                .width(Length::Fixed(260.0)),
            ))
            .add(settings::item(
                fl!("wireguard-editor", "public-key"),
                widget::row::with_capacity(2)
                    .push(widget::text::body(public.clone()))
                    .push(
                        widget::button::icon(icon::from_name("edit-copy-symbolic"))
                            .tooltip(fl!("wireguard-editor", "copy"))
                            .on_press_maybe((!public.is_empty()).then_some(Message::CopyPublic)),
                    )
                    .spacing(spacing.space_xxs)
                    .align_y(cosmic::iced::Alignment::Center),
            ))
            .add(settings::item_row(vec![
                widget::button::standard(fl!("wireguard-editor", "generate"))
                    .on_press(Message::Generate)
                    .into(),
            ]));

        let network = widget::list_column()
            .add(settings::item(
                fl!("wireguard-editor", "addresses"),
                field(
                    &form.addresses,
                    "10.0.0.2/24, fd00::2/64",
                    Message::Addresses,
                ),
            ))
            .add(settings::item(
                fl!("wireguard-editor", "dns"),
                field(&form.dns, "1.1.1.1, 2606:4700::1111", Message::Dns),
            ))
            .add(settings::item(
                fl!("wireguard-editor", "mtu"),
                field(&form.mtu, "1420", Message::Mtu),
            ))
            .add(settings::item(
                fl!("wireguard-editor", "listen-port"),
                field(&form.listen_port, "51820", Message::ListenPort),
            ));

        let mut content = widget::column::with_capacity(4 + form.peers.len())
            .spacing(spacing.space_s)
            .push(interface)
            .push(network);

        for (index, peer) in form.peers.iter().enumerate() {
            content = content.push(peer_view(index, peer));
        }

        content = content.push(
            widget::button::standard(fl!("wireguard-editor", "add-peer"))
                .leading_icon(icon::from_name("list-add-symbolic"))
                .on_press(Message::AddPeer),
        );

        let problem = check(form).err();
        let message = problem
            .and_then(problem_text)
            .or_else(|| self.error.clone());

        let mut body = widget::column::with_capacity(2)
            .spacing(spacing.space_s)
            .push(
                widget::scrollable(content)
                    .apply(widget::container)
                    .max_height(460.0),
            );
        if let Some(message) = message {
            body = body.push(
                widget::text::body(message).class(cosmic::theme::Text::Color(
                    cosmic::theme::active()
                        .cosmic()
                        .destructive_text_color()
                        .into(),
                )),
            );
        }

        dialog = dialog.control(body).primary_action(
            widget::button::suggested(fl!("save"))
                .on_press_maybe((problem.is_none() && !self.saving).then_some(Message::Save)),
        );

        dialog.into()
    }
}

fn peer_view(index: usize, peer: &PeerForm) -> Element<'_, Message> {
    let input = |text: &str, placeholder: &'static str, field: PeerField| {
        widget::text_input(placeholder, text.to_owned())
            .on_input(move |text| Message::Peer(index, field, text))
            .width(Length::Fixed(260.0))
    };

    widget::list_column()
        .add(settings::item(
            fl!("wireguard-editor", "peer", number = ordinal(index)),
            widget::button::text(fl!("wireguard-editor", "remove-peer"))
                .on_press(Message::RemovePeer(index)),
        ))
        .add(settings::item(
            fl!("wireguard-editor", "peer-public-key"),
            input(&peer.public_key, "", PeerField::PublicKey),
        ))
        .add(settings::item(
            fl!("wireguard-editor", "endpoint"),
            input(&peer.endpoint, "vpn.example.com:51820", PeerField::Endpoint),
        ))
        .add(settings::item(
            fl!("wireguard-editor", "allowed-ips"),
            input(&peer.allowed_ips, "0.0.0.0/0, ::/0", PeerField::AllowedIps),
        ))
        .add(settings::item(
            fl!("wireguard-editor", "preshared-key"),
            widget::text_input::secure_input(
                "",
                peer.preshared_key.unsecure().to_owned(),
                Some(Message::TogglePreshared(index)),
                peer.preshared_hidden,
            )
            .on_input(move |key| Message::PeerPreshared(index, SecureString::from(key)))
            .width(Length::Fixed(260.0)),
        ))
        .add(settings::item(
            fl!("wireguard-editor", "keepalive"),
            input(&peer.keepalive, "25", PeerField::Keepalive),
        ))
        .into()
}

/// The peer's number as the dialog shows it, from 1.
fn ordinal(index: usize) -> u32 {
    u32::try_from(index).map_or(u32::MAX, |index| index.saturating_add(1))
}

fn problem_text(problem: Problem) -> Option<String> {
    Some(match problem {
        Problem::Missing => return None,
        Problem::Name => fl!("wireguard-error", "name"),
        Problem::Interface => fl!("wireguard-error", "interface"),
        Problem::PrivateKey => fl!("wireguard-error", "private-key"),
        Problem::Addresses => fl!("wireguard-error", "addresses"),
        Problem::Dns => fl!("wireguard-error", "dns"),
        Problem::Mtu => fl!("wireguard-error", "mtu"),
        Problem::ListenPort => fl!("wireguard-error", "listen-port"),
        Problem::NoPeers => fl!("wireguard-error", "peers"),
        Problem::PeerKey(index) => fl!("wireguard-error", "peer-key", number = ordinal(index)),
        Problem::Endpoint(index) => fl!("wireguard-error", "endpoint", number = ordinal(index)),
        Problem::AllowedIps(index) => {
            fl!("wireguard-error", "allowed-ips", number = ordinal(index))
        }
        Problem::PresharedKey(index) => {
            fl!("wireguard-error", "preshared-key", number = ordinal(index))
        }
        Problem::Keepalive(index) => fl!("wireguard-error", "keepalive", number = ordinal(index)),
    })
}

/// A fresh private key, clamped as `wg genkey` makes it.
pub fn generate_private_key() -> String {
    let secret = StaticSecret::random_from_rng(rand_core::OsRng);
    let mut bytes = secret.to_bytes();
    bytes[0] &= 248;
    bytes[31] &= 127;
    bytes[31] |= 64;
    BASE64.encode(bytes)
}

/// The public key of a base64 private key; `None` when it is not one.
pub fn public_key(private: &str) -> Option<String> {
    let bytes = key_bytes(private)?;
    let public = PublicKey::from(&StaticSecret::from(bytes));
    Some(BASE64.encode(public.as_bytes()))
}

fn key_bytes(text: &str) -> Option<[u8; 32]> {
    BASE64.decode(text.trim()).ok()?.try_into().ok()
}

fn check(form: &Form) -> Result<Checked, Problem> {
    if form.name.trim().is_empty() {
        return Err(Problem::Name);
    }
    if !valid_interface_name(&form.interface) {
        return Err(Problem::Interface);
    }
    if key_bytes(form.private_key.unsecure()).is_none() {
        return Err(Problem::PrivateKey);
    }

    if form.addresses.trim().is_empty() {
        return Err(Problem::Missing);
    }
    let addresses = parse_cidrs(&form.addresses).ok_or(Problem::Addresses)?;
    let dns = parse_ips(&form.dns).ok_or(Problem::Dns)?;
    let mtu = optional_number(&form.mtu, 576, 9000).ok_or(Problem::Mtu)?;
    let listen_port = optional_number(&form.listen_port, 1, 65535).ok_or(Problem::ListenPort)?;

    if form.peers.is_empty() {
        return Err(Problem::NoPeers);
    }

    let mut peers = Vec::with_capacity(form.peers.len());
    for (index, peer) in form.peers.iter().enumerate() {
        if peer.public_key.trim().is_empty() {
            return Err(Problem::Missing);
        }
        if key_bytes(&peer.public_key).is_none() {
            return Err(Problem::PeerKey(index));
        }
        let endpoint = peer.endpoint.trim();
        if !endpoint.is_empty() && !valid_endpoint(endpoint) {
            return Err(Problem::Endpoint(index));
        }
        let allowed_ips = parse_cidrs(&peer.allowed_ips).ok_or(Problem::AllowedIps(index))?;
        let preshared = peer.preshared_key.unsecure().trim();
        if !preshared.is_empty() && key_bytes(preshared).is_none() {
            return Err(Problem::PresharedKey(index));
        }
        let keepalive =
            optional_number(&peer.keepalive, 0, 65535).ok_or(Problem::Keepalive(index))?;

        peers.push(CheckedPeer {
            public_key: peer.public_key.trim().to_owned(),
            endpoint: (!endpoint.is_empty()).then(|| endpoint.to_owned()),
            allowed_ips,
            preshared_key: (!preshared.is_empty()).then(|| preshared.to_owned()),
            keepalive,
        });
    }

    Ok(Checked {
        addresses,
        dns,
        mtu,
        listen_port,
        peers,
    })
}

fn items(text: &str) -> impl Iterator<Item = &str> {
    text.split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

/// `10.0.0.2/24, fd00::2/64`; an address without a prefix is one host.
fn parse_cidrs(text: &str) -> Option<Vec<(IpAddr, u8)>> {
    items(text)
        .map(|item| {
            let (address, prefix) = item.split_once('/').unwrap_or((item, ""));
            let address: IpAddr = address.parse().ok()?;
            let max = if address.is_ipv4() { 32 } else { 128 };
            let prefix = if prefix.is_empty() {
                max
            } else {
                prefix.parse::<u8>().ok().filter(|prefix| *prefix <= max)?
            };
            Some((address, prefix))
        })
        .collect()
}

fn parse_ips(text: &str) -> Option<Vec<IpAddr>> {
    items(text).map(|item| item.parse().ok()).collect()
}

/// `None` when the text is not a number in range; `Some(None)` when it is empty.
fn optional_number(text: &str, min: u32, max: u32) -> Option<Option<u32>> {
    let text = text.trim();
    if text.is_empty() {
        return Some(None);
    }
    text.parse::<u32>()
        .ok()
        .filter(|number| (min..=max).contains(number))
        .map(Some)
}

/// `host:port` or `[v6]:port`.
fn valid_endpoint(text: &str) -> bool {
    let Some((host, port)) = text.rsplit_once(':') else {
        return false;
    };
    let port_ok = port.parse::<u16>().is_ok_and(|port| port > 0);
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && !host.contains(':')
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        }
    };
    port_ok && host_ok
}

fn cidr_text(addresses: impl IntoIterator<Item = (IpAddr, u8)>) -> String {
    addresses
        .into_iter()
        .map(|(address, prefix)| format!("{address}/{prefix}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn string(value: Option<&OwnedValue>) -> Option<String> {
    value.and_then(|value| <&str>::try_from(value).ok().map(str::to_owned))
}

fn number(value: Option<&OwnedValue>) -> Option<u32> {
    value.and_then(|value| u32::try_from(value).ok())
}

fn dicts(value: Option<&OwnedValue>) -> Vec<HashMap<String, OwnedValue>> {
    value
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| Vec::<HashMap<String, OwnedValue>>::try_from(value).ok())
        .unwrap_or_default()
}

/// Reads the profile and its secrets into a form.
async fn load(nm: &NetworkManager, uuid: &str) -> Result<(OwnedObjectPath, Form), String> {
    let saved = nm
        .get_saved_connection(uuid)
        .await
        .map_err(|why| why.to_string())?;
    let raw = nm
        .get_saved_connection_raw(uuid)
        .await
        .map_err(|why| why.to_string())?;

    let connection = zbus::Proxy::new(
        nm.dbus_connection(),
        NM_DEST,
        saved.path.clone(),
        NM_SETTINGS_CONNECTION,
    )
    .await
    .map_err(|why| why.to_string())?;
    let secrets: RawSettings = connection
        .call("GetSecrets", &("wireguard",))
        .await
        .map_err(|why| why.to_string())?;

    let empty = HashMap::new();
    let wg = raw.get("wireguard").unwrap_or(&empty);
    let wg_secrets = secrets.get("wireguard").unwrap_or(&empty);

    let preshared: HashMap<String, String> = dicts(wg_secrets.get("peers"))
        .into_iter()
        .filter_map(|peer| {
            Some((
                string(peer.get("public-key"))?,
                string(peer.get("preshared-key"))?,
            ))
        })
        .collect();

    let peers = dicts(wg.get("peers"))
        .into_iter()
        .map(|peer| {
            let public_key = string(peer.get("public-key")).unwrap_or_default();
            let allowed_ips = peer
                .get("allowed-ips")
                .and_then(|value| value.try_clone().ok())
                .and_then(|value| Vec::<String>::try_from(value).ok())
                .unwrap_or_default()
                .join(", ");
            PeerForm {
                preshared_key: SecureString::from(
                    preshared.get(&public_key).cloned().unwrap_or_default(),
                ),
                preshared_hidden: true,
                endpoint: string(peer.get("endpoint")).unwrap_or_default(),
                allowed_ips,
                keepalive: number(peer.get("persistent-keepalive"))
                    .filter(|seconds| *seconds > 0)
                    .map(|seconds| seconds.to_string())
                    .unwrap_or_default(),
                public_key,
            }
        })
        .collect();

    let mut addresses: Vec<(IpAddr, u8)> = Vec::new();
    let mut dns: Vec<IpAddr> = Vec::new();
    if let Some(ip) = &saved.ipv4 {
        addresses.extend(
            ip.addresses
                .iter()
                .map(|a| (IpAddr::V4(a.address), a.prefix)),
        );
        dns.extend(ip.dns.iter().copied().map(IpAddr::V4));
    }
    if let Some(ip) = &saved.ipv6 {
        addresses.extend(
            ip.addresses
                .iter()
                .map(|a| (IpAddr::V6(a.address), a.prefix)),
        );
        dns.extend(ip.dns.iter().copied().map(IpAddr::V6));
    }

    let positive = |value: Option<u32>| {
        value
            .filter(|value| *value > 0)
            .map(|value| value.to_string())
            .unwrap_or_default()
    };

    let form = Form {
        name: saved.id.clone(),
        interface: saved.interface_name.clone().unwrap_or_default(),
        private_key: SecureString::from(string(wg_secrets.get("private-key")).unwrap_or_default()),
        addresses: cidr_text(addresses),
        dns: dns
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        mtu: positive(number(wg.get("mtu"))),
        listen_port: positive(number(wg.get("listen-port"))),
        peers,
    };

    Ok((saved.path, form))
}

/// Writes the form: `Update` on an existing profile, `AddConnection` for a new one. An active
/// profile is activated again so the new settings take effect.
async fn save(
    nm: &NetworkManager,
    target: Option<(Arc<str>, OwnedObjectPath)>,
    form: &Form,
    checked: Checked,
) -> Result<(), String> {
    let mut settings = match &target {
        Some((uuid, _)) => nm
            .get_saved_connection_raw(uuid)
            .await
            .map_err(|why| why.to_string())?,
        None => RawSettings::new(),
    };

    let owned = |value: Value<'_>| backend::owned(value).map_err(|why| why.to_string());

    let connection = settings.entry("connection".to_owned()).or_default();
    if target.is_none() {
        connection.insert("type".into(), owned(Value::from("wireguard"))?);
        connection.insert(
            "uuid".into(),
            owned(Value::from(uuid::Uuid::new_v4().to_string()))?,
        );
        connection.insert("autoconnect".into(), owned(Value::from(false))?);
    }
    connection.insert("id".into(), owned(Value::from(form.name.trim()))?);
    connection.insert(
        "interface-name".into(),
        owned(Value::from(form.interface.as_str()))?,
    );

    let wg = settings.entry("wireguard".to_owned()).or_default();
    for key in WG_KEYS {
        wg.remove(key);
    }
    wg.insert(
        "private-key".into(),
        owned(Value::from(form.private_key.unsecure().trim()))?,
    );
    wg.insert("private-key-flags".into(), owned(Value::from(0u32))?);
    if let Some(port) = checked.listen_port {
        wg.insert("listen-port".into(), owned(Value::from(port))?);
    }
    if let Some(mtu) = checked.mtu {
        wg.insert("mtu".into(), owned(Value::from(mtu))?);
    }

    let peers: Vec<HashMap<String, Value<'static>>> = checked
        .peers
        .iter()
        .map(|peer| {
            let mut dict = HashMap::from([
                (
                    "public-key".to_owned(),
                    Value::from(peer.public_key.clone()),
                ),
                (
                    "allowed-ips".to_owned(),
                    Value::from(
                        peer.allowed_ips
                            .iter()
                            .map(|(address, prefix)| format!("{address}/{prefix}"))
                            .collect::<Vec<_>>(),
                    ),
                ),
            ]);
            if let Some(endpoint) = &peer.endpoint {
                dict.insert("endpoint".to_owned(), Value::from(endpoint.clone()));
            }
            if let Some(key) = &peer.preshared_key {
                dict.insert("preshared-key".to_owned(), Value::from(key.clone()));
                dict.insert("preshared-key-flags".to_owned(), Value::from(0u32));
            }
            if let Some(seconds) = peer.keepalive {
                dict.insert("persistent-keepalive".to_owned(), Value::from(seconds));
            }
            dict
        })
        .collect();
    wg.insert("peers".into(), owned(Value::from(peers))?);

    for v6 in [false, true] {
        let family: Vec<(IpAddr, u8)> = checked
            .addresses
            .iter()
            .copied()
            .filter(|(address, _)| address.is_ipv6() == v6)
            .collect();
        let section = settings
            .entry(if v6 { "ipv6" } else { "ipv4" }.to_owned())
            .or_default();
        for key in IP_KEYS {
            section.remove(key);
        }

        if family.is_empty() {
            section.insert("method".into(), owned(Value::from("disabled"))?);
            continue;
        }

        section.insert("method".into(), owned(Value::from("manual"))?);
        let data: Vec<HashMap<String, Value<'static>>> = family
            .iter()
            .map(|(address, prefix)| {
                HashMap::from([
                    ("address".to_owned(), Value::from(address.to_string())),
                    ("prefix".to_owned(), Value::from(u32::from(*prefix))),
                ])
            })
            .collect();
        section.insert("address-data".into(), owned(Value::from(data))?);

        // `au` and `aay`: the forms every daemon version reads.
        let dns = if v6 {
            Value::from(
                checked
                    .dns
                    .iter()
                    .filter_map(|server| match server {
                        IpAddr::V6(v6) => Some(v6.octets().to_vec()),
                        IpAddr::V4(_) => None,
                    })
                    .collect::<Vec<Vec<u8>>>(),
            )
        } else {
            Value::from(
                checked
                    .dns
                    .iter()
                    .filter_map(|server| match server {
                        IpAddr::V4(v4) => Some(u32::from_ne_bytes(v4.octets())),
                        IpAddr::V6(_) => None,
                    })
                    .collect::<Vec<u32>>(),
            )
        };
        section.insert("dns".into(), owned(dns)?);
    }

    let Some((uuid, path)) = target else {
        return backend::add_connection(nm, &settings)
            .await
            .map(|_| ())
            .map_err(|why| why.to_string());
    };

    let proxy = zbus::Proxy::new(
        nm.dbus_connection(),
        NM_DEST,
        path.clone(),
        NM_SETTINGS_CONNECTION,
    )
    .await
    .map_err(|why| why.to_string())?;
    proxy
        .call_method("Update", &(settings,))
        .await
        .map_err(|why| why.to_string())?;

    if let Err(why) = reactivate(nm, &uuid, path).await {
        tracing::warn!(%why, "failed to apply the WireGuard settings");
    }
    Ok(())
}

/// Activates the profile again if it is up: WireGuard takes new keys and peers only so.
async fn reactivate(nm: &NetworkManager, uuid: &str, path: OwnedObjectPath) -> zbus::Result<()> {
    let dbus = nm.dbus_connection();
    let manager = zbus::Proxy::new(dbus, NM_DEST, NM_PATH, NM_IFACE).await?;
    let active: Vec<OwnedObjectPath> = manager.get_property("ActiveConnections").await?;

    for active_path in active {
        let connection = zbus::Proxy::new(dbus, NM_DEST, active_path, NM_ACTIVE_CONNECTION).await?;
        let active_uuid: String = connection.get_property("Uuid").await?;
        if active_uuid == uuid {
            let root = OwnedObjectPath::try_from("/").map_err(zbus::Error::from)?;
            manager
                .call_method("ActivateConnection", &(path, root.clone(), root))
                .await?;
            break;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn public_key_matches_rfc_7748() {
        // RFC 7748, 6.1: Alice's key pair.
        let private = BASE64.encode(hex(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        ));
        let public = BASE64.encode(hex(
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
        ));
        assert_eq!(public_key(&private), Some(public));
        assert_eq!(public_key("not a key"), None);
        assert_eq!(public_key(&BASE64.encode([0u8; 16])), None);
    }

    #[test]
    fn generated_keys_are_clamped() {
        let key = generate_private_key();
        let bytes = key_bytes(&key).unwrap();
        assert_eq!(key.len(), 44);
        assert_eq!(bytes[0] & 7, 0);
        assert_eq!(bytes[31] & 128, 0);
        assert_eq!(bytes[31] & 64, 64);
        assert_ne!(generate_private_key(), key);
    }

    #[test]
    fn cidrs() {
        assert_eq!(
            parse_cidrs("10.0.0.2/24, fd00::2/64"),
            Some(vec![
                ("10.0.0.2".parse().unwrap(), 24),
                ("fd00::2".parse().unwrap(), 64)
            ])
        );
        assert_eq!(
            parse_cidrs("10.0.0.2"),
            Some(vec![("10.0.0.2".parse().unwrap(), 32)])
        );
        assert_eq!(parse_cidrs(""), Some(vec![]));
        assert_eq!(parse_cidrs("10.0.0.2/33"), None);
        assert_eq!(parse_cidrs("10.0.0/24"), None);
        assert_eq!(
            parse_cidrs("0.0.0.0/0,::/0"),
            Some(vec![
                ("0.0.0.0".parse().unwrap(), 0),
                ("::".parse().unwrap(), 0)
            ])
        );
    }

    #[test]
    fn endpoints() {
        assert!(valid_endpoint("vpn.example.com:51820"));
        assert!(valid_endpoint("203.0.113.1:51820"));
        assert!(valid_endpoint("[2001:db8::1]:51820"));
        assert!(!valid_endpoint("vpn.example.com"));
        assert!(!valid_endpoint("vpn.example.com:0"));
        assert!(!valid_endpoint("vpn.example.com:70000"));
        assert!(!valid_endpoint("2001:db8::1:51820"));
        assert!(!valid_endpoint(":51820"));
    }

    #[test]
    fn numbers() {
        assert_eq!(optional_number("", 1, 10), Some(None));
        assert_eq!(optional_number(" 5 ", 1, 10), Some(Some(5)));
        assert_eq!(optional_number("11", 1, 10), None);
        assert_eq!(optional_number("x", 1, 10), None);
    }

    fn form() -> Form {
        Form {
            name: "Office".into(),
            interface: "wg0".into(),
            private_key: SecureString::from(generate_private_key()),
            addresses: "10.0.0.2/24".into(),
            dns: String::new(),
            mtu: String::new(),
            listen_port: String::new(),
            peers: vec![PeerForm {
                public_key: public_key(&generate_private_key()).unwrap(),
                endpoint: "vpn.example.com:51820".into(),
                allowed_ips: "0.0.0.0/0".into(),
                ..PeerForm::default()
            }],
        }
    }

    #[test]
    fn form_checks() {
        assert!(check(&form()).is_ok());

        let mut bad = form();
        bad.interface = "wg 0".into();
        assert_eq!(check(&bad).err(), Some(Problem::Interface));

        let mut bad = form();
        bad.addresses.clear();
        assert_eq!(check(&bad).err(), Some(Problem::Missing));

        let mut bad = form();
        bad.addresses = "10.0.0/24".into();
        assert_eq!(check(&bad).err(), Some(Problem::Addresses));

        let mut fresh = form();
        fresh.peers[0].public_key.clear();
        assert_eq!(check(&fresh).err(), Some(Problem::Missing));

        let mut bad = form();
        bad.peers.clear();
        assert_eq!(check(&bad).err(), Some(Problem::NoPeers));

        let mut bad = form();
        bad.peers[0].preshared_key = SecureString::from("short".to_owned());
        assert_eq!(check(&bad).err(), Some(Problem::PresharedKey(0)));

        let mut server = form();
        server.peers[0].endpoint.clear();
        assert!(check(&server).is_ok());
    }
}
