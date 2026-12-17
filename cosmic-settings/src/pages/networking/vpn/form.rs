// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: the "Add VPN connection" dialog. L2TP/IPsec, SSTP and IKEv2 are made from a short form
//! of their own; a missing NetworkManager plugin is installed on request as an optional
//! component. WireGuard and OpenVPN are handed to their own paths: the WireGuard dialog and the
//! import of the provider's file.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, icon, settings};
use cosmic::{Apply, Element, Task};
use nmrs::NetworkManager;
use nmrs::raw::zbus;
use nmrs::raw::zvariant::{OwnedObjectPath, Value};
use secure_string::SecureString;

use super::super::backend::{self, RawSettings, section};
use super::plugin;
use crate::pages::applications::optional_components::{
    Outcome, Updates, pending_updates, run_helper,
};

/// `password-flags` and the other `<secret>-flags`: kept in the profile, asked for every time,
/// not needed at all.
const FLAG_KEPT: &str = "0";
const FLAG_ASKED: &str = "2";
const FLAG_NOT_REQUIRED: &str = "4";

/// strongswan refuses a shorter pre-shared key.
const IKE_PSK_MIN: usize = 20;

/// OpenConnect's `protocol` values the form offers: Cisco AnyConnect, GlobalProtect, Fortinet,
/// Pulse.
const OC_PROTOCOLS: [&str; 4] = ["anyconnect", "gp", "fortinet", "pulse"];

/// `user.data` key of an OpenConnect profile: the user name the network applet signs in with.
/// The plugin checks `vpn.data` against its own keys, so the name does not go there.
const OC_USER_KEY: &str = "fun.wmde.openconnect-user";

/// The flags of what signing in to OpenConnect gives.
const OC_SECRET_FLAGS: [&str; 4] = [
    "cookie-flags",
    "gateway-flags",
    "gwcert-flags",
    "resolve-flags",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    L2tp,
    Sstp,
    Ikev2,
    OpenConnect,
    WireGuard,
    OpenVpn,
}

impl Kind {
    const ALL: [Self; 6] = [
        Self::L2tp,
        Self::Sstp,
        Self::Ikev2,
        Self::OpenConnect,
        Self::WireGuard,
        Self::OpenVpn,
    ];

    /// The `name=` of the plugin's `.name` file.
    fn plugin(self) -> Option<&'static str> {
        match self {
            Self::L2tp => Some("l2tp"),
            Self::Sstp => Some("sstp"),
            Self::Ikev2 => Some("strongswan"),
            Self::OpenConnect => Some("openconnect"),
            Self::WireGuard | Self::OpenVpn => None,
        }
    }

    fn service(self) -> &'static str {
        match self {
            Self::L2tp => "org.freedesktop.NetworkManager.l2tp",
            Self::Sstp => "org.freedesktop.NetworkManager.sstp",
            Self::Ikev2 => "org.freedesktop.NetworkManager.strongswan",
            Self::OpenConnect => "org.freedesktop.NetworkManager.openconnect",
            Self::WireGuard | Self::OpenVpn => "",
        }
    }

    /// The optional component that brings the plugin.
    fn component(self) -> Option<&'static str> {
        match self {
            Self::L2tp => Some("vpn-l2tp"),
            Self::Sstp => Some("vpn-sstp"),
            Self::Ikev2 => Some("vpn-ikev2"),
            Self::OpenConnect => Some("vpn-openconnect"),
            Self::WireGuard | Self::OpenVpn => None,
        }
    }

    fn label(self) -> String {
        match self {
            Self::L2tp => fl!("vpn-add", "l2tp"),
            Self::Sstp => fl!("vpn-add", "sstp"),
            Self::Ikev2 => fl!("vpn-add", "ikev2"),
            Self::OpenConnect => fl!("vpn-add", "openconnect"),
            Self::WireGuard => fl!("vpn-add", "wireguard"),
            Self::OpenVpn => fl!("vpn-add", "openvpn"),
        }
    }
}

/// How an L2TP/IPsec machine proves itself to the IPsec gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpsecAuth {
    Psk,
    Certificate,
}

/// How an IKEv2 user signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IkeAuth {
    Eap,
    Certificate,
    Psk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileField {
    MachineCa,
    MachineCert,
    MachineKey,
    SstpCa,
    IkeServerCert,
    IkeUserCert,
    IkeUserKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    Password,
    Psk,
    KeyPassword,
}

#[derive(Clone, Debug)]
pub enum Message {
    Kind(usize),
    Name(String),
    Server(String),
    User(String),
    Secret(Secret, SecureString),
    ToggleSecret(Secret),
    KeepPassword(bool),
    IpsecAuth(usize),
    IkeAuth(usize),
    OcProtocol(usize),
    PickFile(FileField),
    File(FileField, Option<PathBuf>),
    ClearFile(FileField),
    IgnoreCert(bool),
    Advanced(bool),
    Ike(String),
    Esp(String),
    Install,
    Installed(Outcome),
    /// Pending updates or a failed check stopped the install before it started.
    NotInstalled(Updates),
    Create,
    Created(Result<(), String>),
    /// WireGuard or OpenVPN is chosen: the page opens its own way for it.
    Continue(Kind),
    Loaded(Result<Box<Loaded>, String>),
    /// The profile is of a kind or a sign-in the form does not show: the page opens the
    /// plugin dialog instead.
    Unsupported(Arc<str>),
    Cancel,
}

type VpnValues = (HashMap<String, String>, HashMap<String, String>);

/// `vpn.data` and, when the stored secrets were read, `vpn.secrets` of an edited profile.
type SavedValues = (HashMap<String, String>, Option<HashMap<String, String>>);

/// Where an edited profile lives.
#[derive(Clone, Debug)]
pub struct Target {
    uuid: Arc<str>,
    path: OwnedObjectPath,
}

/// A profile read back into the form.
#[derive(Clone, Debug)]
pub struct Loaded {
    target: Target,
    kind: Kind,
    name: String,
    server: String,
    user: String,
    password: SecureString,
    psk: SecureString,
    key_password: SecureString,
    keep_password: bool,
    ipsec_auth: IpsecAuth,
    ike_auth: IkeAuth,
    oc_protocol: usize,
    files: HashMap<FileField, PathBuf>,
    ignore_cert: bool,
    ike: String,
    esp: String,
    /// The stored secrets were read; when not, the save leaves them alone.
    secrets_known: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    /// A required field is still empty: the button is off, nothing is said.
    Missing,
    Server,
    IkePsk,
}

#[derive(Debug)]
pub struct Editor {
    /// The profile being edited; `None` for a new one.
    target: Option<Target>,
    loading: bool,
    /// The stored secrets were read, or there are none yet: the secret fields are live.
    secrets_known: bool,
    kind: Kind,
    kinds: Vec<String>,
    /// `name=` of the installed plugins.
    installed: Vec<String>,
    name: String,
    server: String,
    user: String,
    password: SecureString,
    psk: SecureString,
    key_password: SecureString,
    hidden: [bool; 3],
    keep_password: bool,
    ipsec_auth: IpsecAuth,
    ipsec_choices: Vec<String>,
    ike_auth: IkeAuth,
    ike_choices: Vec<String>,
    oc_protocol: usize,
    oc_choices: Vec<String>,
    files: HashMap<FileField, PathBuf>,
    ignore_cert: bool,
    advanced: bool,
    ike: String,
    esp: String,
    installing: bool,
    busy: bool,
    error: Option<String>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            target: None,
            loading: false,
            secrets_known: true,
            kind: Kind::L2tp,
            kinds: Kind::ALL.iter().map(|kind| kind.label()).collect(),
            installed: plugin::plugin_names(),
            name: String::new(),
            server: String::new(),
            user: String::new(),
            password: SecureString::from(String::new()),
            psk: SecureString::from(String::new()),
            key_password: SecureString::from(String::new()),
            hidden: [true; 3],
            keep_password: true,
            ipsec_auth: IpsecAuth::Psk,
            ipsec_choices: vec![fl!("vpn-add", "psk"), fl!("vpn-add", "certificate")],
            ike_auth: IkeAuth::Eap,
            ike_choices: vec![
                fl!("vpn-add", "eap"),
                fl!("vpn-add", "certificate"),
                fl!("vpn-add", "psk"),
            ],
            oc_protocol: 0,
            oc_choices: vec![
                fl!("vpn-add", "anyconnect"),
                fl!("vpn-add", "globalprotect"),
                fl!("vpn-add", "fortinet"),
                fl!("vpn-add", "pulse"),
            ],
            files: HashMap::new(),
            ignore_cert: false,
            advanced: false,
            ike: String::new(),
            esp: String::new(),
            installing: false,
            busy: false,
            error: None,
        }
    }
}

/// Handles a dialog message. `editor` becomes `None` when the dialog closes. `Created(Ok)` and
/// `Continue` also concern the page.
pub fn update(
    editor: &mut Option<Editor>,
    nm: Option<&NetworkManager>,
    message: Message,
) -> Task<Message> {
    let Some(form) = editor.as_mut() else {
        return Task::none();
    };

    match message {
        Message::Kind(index) => {
            if let Some(kind) = Kind::ALL.get(index) {
                form.kind = *kind;
                form.error = None;
            }
        }
        Message::Name(text) => form.name = text,
        Message::Server(text) => form.server = text,
        Message::User(text) => form.user = text,
        Message::Secret(which, value) => *form.secret_mut(which) = value,
        Message::ToggleSecret(which) => form.hidden[which as usize] ^= true,
        Message::KeepPassword(keep) => form.keep_password = keep,
        Message::IpsecAuth(index) => {
            form.ipsec_auth = [IpsecAuth::Psk, IpsecAuth::Certificate][index.min(1)];
        }
        Message::IkeAuth(index) => {
            form.ike_auth = [IkeAuth::Eap, IkeAuth::Certificate, IkeAuth::Psk][index.min(2)];
        }
        Message::OcProtocol(index) => form.oc_protocol = index.min(OC_PROTOCOLS.len() - 1),
        Message::PickFile(field) => return pick_file(field),
        Message::File(field, Some(path)) => {
            form.files.insert(field, path);
        }
        Message::File(_, None) => (),
        Message::ClearFile(field) => {
            form.files.remove(&field);
        }
        Message::IgnoreCert(ignore) => form.ignore_cert = ignore,
        Message::Advanced(open) => form.advanced = open,
        Message::Ike(text) => form.ike = text,
        Message::Esp(text) => form.esp = text,

        Message::Install => {
            let Some(component) = form.kind.component() else {
                return Task::none();
            };
            form.installing = true;
            form.error = None;
            // The helper installs with -Syu: with updates pending it would upgrade the whole
            // system on the way, so it waits for them as the optional components page does.
            return cosmic::task::future(async move {
                match pending_updates().await {
                    Updates::UpToDate => Message::Installed(
                        run_helper(Vec::new(), vec![component.to_owned()], None).await,
                    ),
                    updates => Message::NotInstalled(updates),
                }
            });
        }
        Message::NotInstalled(updates) => {
            form.installing = false;
            form.error = Some(match updates {
                Updates::Pending(count) => fl!("vpn-add-error", "updates", count = count),
                _ => fl!("vpn-add-error", "check-updates"),
            });
        }
        Message::Installed(outcome) => {
            form.installing = false;
            form.installed = plugin::plugin_names();
            let plugin_there = form
                .kind
                .plugin()
                .is_some_and(|name| form.installed.iter().any(|n| n == name));
            form.error = match outcome {
                Outcome::Done(_) if plugin_there => None,
                Outcome::Done(_) => {
                    tracing::error!(kind = ?form.kind, "installed, but the VPN plugin is not there");
                    Some(fl!("vpn-add-error", "not-seen"))
                }
                Outcome::Cancelled => None,
                Outcome::NotAuthorized => Some(fl!("vpn-add-error", "not-authorized")),
                Outcome::Busy => Some(fl!("vpn-add-error", "busy")),
                Outcome::Failed(why) => {
                    tracing::error!(why, "failed to install the VPN plugin");
                    Some(fl!("vpn-add-error", "install"))
                }
            };
        }

        Message::Create => {
            let (Some(nm), false) = (nm.cloned(), form.busy) else {
                return Task::none();
            };
            if form.check().is_err() {
                return Task::none();
            }
            let settings = match form.settings() {
                Ok(settings) => settings,
                Err(why) => {
                    tracing::error!(why, "failed to build the VPN profile");
                    form.error = Some(fl!("vpn-add-error", "create"));
                    return Task::none();
                }
            };

            form.busy = true;
            form.error = None;
            let Some(target) = form.target.clone() else {
                return cosmic::task::future(async move {
                    Message::Created(
                        backend::add_connection(&nm, &settings)
                            .await
                            .map(|_| ())
                            .map_err(|why| why.to_string()),
                    )
                });
            };

            // Editing: the profile as it is now, with the form over it.
            let edited = form.kind;
            // Unread secrets are not the form's to write: the stored ones stay.
            let form_values = form
                .vpn_values()
                .map(|(data, secrets)| (data, form.secrets_known.then_some(secrets)));
            let name = form.name.trim().to_owned();
            let user = form.user.trim().to_owned();
            return cosmic::task::future(async move {
                Message::Created(
                    update_profile(&nm, &target, edited, name, user, form_values).await,
                )
            });
        }
        Message::Loaded(Ok(loaded)) => {
            form.fill_from(*loaded);
            form.loading = false;
        }
        Message::Loaded(Err(why)) => {
            tracing::error!(why, "failed to read the VPN connection");
            form.loading = false;
            form.error = Some(fl!("vpn-plugin-error", "load"));
        }
        Message::Created(Ok(()))
        | Message::Cancel
        | Message::Continue(_)
        | Message::Unsupported(_) => *editor = None,
        Message::Created(Err(why)) => {
            tracing::error!(why, "failed to save the VPN connection");
            form.busy = false;
            form.error = Some(fl!("vpn-add-error", "create"));
        }
    }

    Task::none()
}

/// Opens the dialog on an existing profile. A kind or a sign-in the form does not show answers
/// `Unsupported`, and the page opens the plugin dialog instead.
pub fn open(nm: NetworkManager, uuid: Arc<str>) -> (Editor, Task<Message>) {
    let editor = Editor {
        loading: true,
        ..Editor::default()
    };
    let task = cosmic::task::future(async move {
        match load(&nm, &uuid).await {
            Ok(Some(loaded)) => Message::Loaded(Ok(Box::new(loaded))),
            Ok(None) => Message::Unsupported(uuid),
            Err(why) => Message::Loaded(Err(why)),
        }
    });
    (editor, task)
}

/// `vpn.data` keys the form writes for a kind: replaced on save, the rest of the profile kept.
fn managed_keys(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::L2tp => &[
            "gateway",
            "user",
            "user-auth-type",
            "ipsec-enabled",
            "machine-auth-type",
            "machine-ca",
            "machine-cert",
            "machine-key",
            "ipsec-ike",
            "ipsec-esp",
            "password-flags",
            "ipsec-psk-flags",
            "machine-certpass-flags",
            "user-certpass-flags",
        ],
        Kind::Sstp => &[
            "gateway",
            "user",
            "ca-cert",
            "ignore-cert-warn",
            "password-flags",
            "tls-user-key-secret-flags",
            "proxy-password-flags",
        ],
        Kind::Ikev2 => &[
            "address",
            "virtual",
            "certificate",
            "method",
            "user",
            "cert-source",
            "usercert",
            "userkey",
            "proposal",
            "ike",
            "esp",
            "password-flags",
            "userkey-password-flags",
        ],
        Kind::OpenConnect => &[
            "gateway",
            "protocol",
            "authtype",
            "cookie-flags",
            "gateway-flags",
            "gwcert-flags",
            "resolve-flags",
        ],
        Kind::WireGuard | Kind::OpenVpn => &[],
    }
}

/// Reads a profile into the form; `None` when the form cannot show it whole: another plugin,
/// L2TP without IPsec or with a user certificate, SSTP by TLS, IKEv2 by agent or smartcard.
async fn load(nm: &NetworkManager, uuid: &str) -> Result<Option<Loaded>, String> {
    let saved = nm
        .get_saved_connection(uuid)
        .await
        .map_err(|why| why.to_string())?;
    let raw = nm
        .get_saved_connection_raw(uuid)
        .await
        .map_err(|why| why.to_string())?;

    let vpn = raw.get("vpn");
    let service = vpn
        .and_then(|vpn| vpn.get("service-type"))
        .and_then(|value| <&str>::try_from(value).ok())
        .unwrap_or_default();
    let Some(kind) = Kind::ALL
        .into_iter()
        .find(|kind| kind.plugin().is_some() && kind.service() == service)
    else {
        return Ok(None);
    };

    let data: HashMap<String, String> = vpn
        .and_then(|vpn| vpn.get("data"))
        .and_then(|data| data.try_clone().ok())
        .and_then(|data| HashMap::try_from(data).ok())
        .unwrap_or_default();

    // A plugin keeps no secret in the profile when they are an agent's: then there is none.
    // Unread secrets lock the secret fields, and the save leaves the stored ones alone.
    // OpenConnect keeps none at all: signing in gives them, and the form has no field for them.
    let stored = if kind == Kind::OpenConnect {
        Some(RawSettings::new())
    } else {
        backend::stored_secrets(nm, &saved.path, "vpn").await
    };
    let secrets_known = stored.is_some();
    let secrets: HashMap<String, String> = stored
        .unwrap_or_default()
        .get("vpn")
        .and_then(|vpn| vpn.get("secrets"))
        .and_then(|secrets| secrets.try_clone().ok())
        .and_then(|secrets| HashMap::try_from(secrets).ok())
        .unwrap_or_default();

    let user_data = user_data_of(&raw);

    Ok(loaded(
        kind,
        Target {
            uuid: Arc::from(uuid),
            path: saved.path,
        },
        saved.id,
        &data,
        &secrets,
        &user_data,
    )
    .map(|loaded| Loaded {
        secrets_known,
        ..loaded
    }))
}

/// The form of a profile's `vpn.data` and secrets; `None` when the form cannot show it whole.
fn loaded(
    kind: Kind,
    target: Target,
    name: String,
    data: &HashMap<String, String>,
    secrets: &HashMap<String, String>,
    user_data: &HashMap<String, String>,
) -> Option<Loaded> {
    let get = |key: &str| data.get(key).cloned().unwrap_or_default();
    let secret = |key: &str| SecureString::from(secrets.get(key).cloned().unwrap_or_default());
    let yes = |key: &str| data.get(key).is_some_and(|value| value == "yes");
    let mut files = HashMap::new();
    let mut file = |field, key: &str| {
        if let Some(path) = data.get(key).filter(|path| !path.is_empty()) {
            files.insert(field, PathBuf::from(path));
        }
    };

    let mut form = Loaded {
        target,
        kind,
        name,
        server: String::new(),
        user: get("user"),
        password: secret("password"),
        psk: SecureString::from(String::new()),
        key_password: SecureString::from(String::new()),
        keep_password: data
            .get("password-flags")
            .is_none_or(|flags| flags != FLAG_ASKED),
        ipsec_auth: IpsecAuth::Psk,
        ike_auth: IkeAuth::Eap,
        oc_protocol: 0,
        files: HashMap::new(),
        ignore_cert: false,
        ike: String::new(),
        esp: String::new(),
        secrets_known: true,
    };

    match kind {
        Kind::L2tp => {
            if !yes("ipsec-enabled") || data.get("user-auth-type").is_some_and(|t| t == "tls") {
                return None;
            }
            form.server = get("gateway");
            form.ike = get("ipsec-ike");
            form.esp = get("ipsec-esp");
            if data.get("machine-auth-type").is_some_and(|t| t == "tls") {
                form.ipsec_auth = IpsecAuth::Certificate;
                form.key_password = secret("machine-certpass");
                file(FileField::MachineCa, "machine-ca");
                file(FileField::MachineCert, "machine-cert");
                file(FileField::MachineKey, "machine-key");
            } else {
                form.psk = secret("ipsec-psk");
            }
        }
        Kind::Sstp => {
            if data.get("connection-type").is_some_and(|t| t == "tls") {
                return None;
            }
            form.server = get("gateway");
            form.ignore_cert = yes("ignore-cert-warn");
            file(FileField::SstpCa, "ca-cert");
        }
        Kind::Ikev2 => {
            if data
                .get("cert-source")
                .is_some_and(|source| source != "file")
            {
                return None;
            }
            form.server = get("address");
            file(FileField::IkeServerCert, "certificate");
            match data.get("method").map(String::as_str) {
                Some("eap") | None => form.ike_auth = IkeAuth::Eap,
                Some("cert") => {
                    form.ike_auth = IkeAuth::Certificate;
                    form.key_password = secret("userkey-password");
                    file(FileField::IkeUserCert, "usercert");
                    file(FileField::IkeUserKey, "userkey");
                }
                Some("psk") => {
                    form.ike_auth = IkeAuth::Psk;
                    form.psk = secret("password");
                    form.password = SecureString::from(String::new());
                }
                Some(_) => return None,
            }
            if yes("proposal") {
                form.ike = get("ike");
                form.esp = get("esp");
            }
        }
        // Only password sign-in on the four protocols the form offers.
        Kind::OpenConnect => {
            if data.get("authtype").is_some_and(|kind| kind != "password") {
                return None;
            }
            form.server = get("gateway");
            form.user = user_data.get(OC_USER_KEY).cloned().unwrap_or_default();
            form.oc_protocol = match data.get("protocol").map(String::as_str) {
                None => 0,
                Some(protocol) => OC_PROTOCOLS.iter().position(|p| *p == protocol)?,
            };
        }
        Kind::WireGuard | Kind::OpenVpn => return None,
    }

    form.files = files;
    Some(form)
}

/// The `user.data` pairs of a profile.
fn user_data_of(settings: &RawSettings) -> HashMap<String, String> {
    settings
        .get("user")
        .and_then(|user| user.get("data"))
        .and_then(|data| data.try_clone().ok())
        .and_then(|data| HashMap::try_from(data).ok())
        .unwrap_or_default()
}

/// Writes the form over the profile as it is now.
async fn update_profile(
    nm: &NetworkManager,
    target: &Target,
    kind: Kind,
    name: String,
    user: String,
    values: Result<SavedValues, String>,
) -> Result<(), String> {
    let (new_data, secrets) = values?;
    let existing = nm
        .get_saved_connection_raw(&target.uuid)
        .await
        .map_err(|why| why.to_string())?;
    let settings = merge(existing, kind, &name, &user, new_data, secrets)?;

    let proxy = zbus::Proxy::new(
        nm.dbus_connection(),
        "org.freedesktop.NetworkManager",
        target.path.clone(),
        "org.freedesktop.NetworkManager.Settings.Connection",
    )
    .await
    .map_err(|why| why.to_string())?;
    proxy
        .call_method("Update", &(settings,))
        .await
        .map_err(|why| why.to_string())?;
    Ok(())
}

/// `existing` with the form's values over it. Keys the form writes are replaced; others, from
/// an import or another editor, stay. The form read every secret it shows, so the secrets it
/// sends are the whole set.
fn merge(
    mut existing: RawSettings,
    kind: Kind,
    name: &str,
    user: &str,
    new_data: HashMap<String, String>,
    secrets: Option<HashMap<String, String>>,
) -> Result<RawSettings, String> {
    let owned = |value: Value<'_>| backend::owned(value).map_err(|why| why.to_string());

    existing
        .entry("connection".to_owned())
        .or_default()
        .insert("id".into(), owned(Value::from(name))?);

    let vpn = existing.entry("vpn".to_owned()).or_default();
    let mut data = vpn
        .get("data")
        .and_then(|data| data.try_clone().ok())
        .and_then(|data| HashMap::<String, String>::try_from(data).ok())
        .unwrap_or_default();
    for key in managed_keys(kind) {
        data.remove(*key);
    }
    data.extend(new_data);
    vpn.insert("data".into(), owned(Value::from(data))?);
    // Without secrets in it, Update keeps the stored ones.
    if let Some(secrets) = secrets {
        vpn.insert("secrets".into(), owned(Value::from(secrets))?);
    }

    // The OpenConnect user name; other `user.data` keys - the applet's, profiles' - stay.
    if kind == Kind::OpenConnect {
        let mut user_data = user_data_of(&existing);
        if user.is_empty() {
            user_data.remove(OC_USER_KEY);
        } else {
            user_data.insert(OC_USER_KEY.to_owned(), user.to_owned());
        }
        existing
            .entry("user".to_owned())
            .or_default()
            .insert("data".into(), owned(Value::from(user_data))?);
    }

    Ok(existing)
}

impl Editor {
    fn fill_from(&mut self, loaded: Loaded) {
        self.advanced = !loaded.ike.is_empty() || !loaded.esp.is_empty();
        self.target = Some(loaded.target);
        self.kind = loaded.kind;
        self.name = loaded.name;
        self.server = loaded.server;
        self.user = loaded.user;
        self.password = loaded.password;
        self.psk = loaded.psk;
        self.key_password = loaded.key_password;
        self.keep_password = loaded.keep_password;
        self.ipsec_auth = loaded.ipsec_auth;
        self.ike_auth = loaded.ike_auth;
        self.oc_protocol = loaded.oc_protocol;
        self.files = loaded.files;
        self.ignore_cert = loaded.ignore_cert;
        self.ike = loaded.ike;
        self.esp = loaded.esp;
        self.secrets_known = loaded.secrets_known;
    }

    fn secret(&self, which: Secret) -> &SecureString {
        match which {
            Secret::Password => &self.password,
            Secret::Psk => &self.psk,
            Secret::KeyPassword => &self.key_password,
        }
    }

    fn secret_mut(&mut self, which: Secret) -> &mut SecureString {
        match which {
            Secret::Password => &mut self.password,
            Secret::Psk => &mut self.psk,
            Secret::KeyPassword => &mut self.key_password,
        }
    }

    fn plugin_missing(&self) -> bool {
        self.kind
            .plugin()
            .is_some_and(|name| !self.installed.iter().any(|n| n == name))
    }

    fn file(&self, field: FileField) -> Option<&PathBuf> {
        self.files.get(&field)
    }

    /// Whether the form can be saved; `Err(Missing)` keeps the button off without a word.
    fn check(&self) -> Result<(), Problem> {
        let required = |text: &str| {
            if text.trim().is_empty() {
                Err(Problem::Missing)
            } else {
                Ok(())
            }
        };
        let file = |field| self.file(field).map(|_| ()).ok_or(Problem::Missing);

        required(&self.name)?;
        required(&self.server)?;
        if self.server.trim().contains(char::is_whitespace) {
            return Err(Problem::Server);
        }

        match self.kind {
            Kind::L2tp => {
                required(&self.user)?;
                match self.ipsec_auth {
                    IpsecAuth::Psk if self.secrets_known => required(self.psk.unsecure()),
                    IpsecAuth::Psk => Ok(()),
                    IpsecAuth::Certificate => {
                        file(FileField::MachineCert)?;
                        file(FileField::MachineKey)
                    }
                }
            }
            Kind::Sstp => required(&self.user),
            Kind::Ikev2 => match self.ike_auth {
                IkeAuth::Eap => required(&self.user),
                IkeAuth::Certificate => {
                    file(FileField::IkeUserCert)?;
                    file(FileField::IkeUserKey)
                }
                IkeAuth::Psk if !self.secrets_known => Ok(()),
                IkeAuth::Psk => {
                    required(self.psk.unsecure())?;
                    if self.psk.unsecure().len() < IKE_PSK_MIN {
                        Err(Problem::IkePsk)
                    } else {
                        Ok(())
                    }
                }
            },
            Kind::OpenConnect | Kind::WireGuard | Kind::OpenVpn => Ok(()),
        }
    }

    /// `vpn.data` and `vpn.secrets` of the form. Every secret of the plugin gets its flags
    /// written out, `4` for those this way of signing in does not use: the network applet asks
    /// for exactly the secrets flagged `1` or `2`.
    fn vpn_values(&self) -> Result<VpnValues, String> {
        let mut data: HashMap<String, String> = HashMap::new();
        let mut secrets: HashMap<String, String> = HashMap::new();
        let set = |data: &mut HashMap<String, String>, key: &str, value: &str| {
            data.insert(key.to_owned(), value.to_owned());
        };

        let server = self.server.trim();
        let user = self.user.trim();
        let path = |field| {
            self.file(field)
                .map(|path| path.to_string_lossy().into_owned())
        };

        // The user's password: kept in the profile, or asked for every time.
        let password = |data: &mut HashMap<String, String>,
                        secrets: &mut HashMap<String, String>| {
            if self.keep_password {
                set(data, "password-flags", FLAG_KEPT);
                if !self.password.unsecure().is_empty() {
                    secrets.insert("password".to_owned(), self.password.unsecure().to_owned());
                }
            } else {
                set(data, "password-flags", FLAG_ASKED);
            }
        };

        // A key's password is kept when given; an unencrypted key needs none.
        let key_password = |flags: &str,
                            secret: &str,
                            data: &mut HashMap<String, String>,
                            secrets: &mut HashMap<String, String>| {
            if self.key_password.unsecure().is_empty() {
                set(data, flags, FLAG_NOT_REQUIRED);
            } else {
                set(data, flags, FLAG_KEPT);
                secrets.insert(secret.to_owned(), self.key_password.unsecure().to_owned());
            }
        };

        let unused = |data: &mut HashMap<String, String>, flags: &[&str]| {
            for key in flags {
                set(data, key, FLAG_NOT_REQUIRED);
            }
        };

        match self.kind {
            Kind::L2tp => {
                unused(
                    &mut data,
                    &[
                        "ipsec-psk-flags",
                        "machine-certpass-flags",
                        "user-certpass-flags",
                    ],
                );
                set(&mut data, "gateway", server);
                set(&mut data, "user", user);
                set(&mut data, "user-auth-type", "password");
                set(&mut data, "ipsec-enabled", "yes");
                match self.ipsec_auth {
                    // The PSK lives in the profile: NetworkManager then asks an agent only for
                    // the user's password.
                    IpsecAuth::Psk => {
                        set(&mut data, "machine-auth-type", "psk");
                        set(&mut data, "ipsec-psk-flags", FLAG_KEPT);
                        secrets.insert("ipsec-psk".to_owned(), self.psk.unsecure().to_owned());
                    }
                    IpsecAuth::Certificate => {
                        set(&mut data, "machine-auth-type", "tls");
                        for (field, key) in [
                            (FileField::MachineCa, "machine-ca"),
                            (FileField::MachineCert, "machine-cert"),
                            (FileField::MachineKey, "machine-key"),
                        ] {
                            if let Some(path) = path(field) {
                                set(&mut data, key, &path);
                            }
                        }
                        key_password(
                            "machine-certpass-flags",
                            "machine-certpass",
                            &mut data,
                            &mut secrets,
                        );
                    }
                }
                if self.advanced {
                    if !self.ike.trim().is_empty() {
                        set(&mut data, "ipsec-ike", self.ike.trim());
                    }
                    if !self.esp.trim().is_empty() {
                        set(&mut data, "ipsec-esp", self.esp.trim());
                    }
                }
                password(&mut data, &mut secrets);
            }

            Kind::Sstp => {
                unused(
                    &mut data,
                    &["tls-user-key-secret-flags", "proxy-password-flags"],
                );
                set(&mut data, "gateway", server);
                set(&mut data, "user", user);
                if self.ignore_cert {
                    set(&mut data, "ignore-cert-warn", "yes");
                } else if let Some(path) = path(FileField::SstpCa) {
                    set(&mut data, "ca-cert", &path);
                }
                password(&mut data, &mut secrets);
            }

            Kind::Ikev2 => {
                unused(&mut data, &["password-flags", "userkey-password-flags"]);
                set(&mut data, "address", server);
                set(&mut data, "virtual", "yes");
                if let Some(path) = path(FileField::IkeServerCert) {
                    set(&mut data, "certificate", &path);
                }
                match self.ike_auth {
                    IkeAuth::Eap => {
                        set(&mut data, "method", "eap");
                        set(&mut data, "user", user);
                        password(&mut data, &mut secrets);
                    }
                    IkeAuth::Certificate => {
                        set(&mut data, "method", "cert");
                        set(&mut data, "cert-source", "file");
                        if let Some(path) = path(FileField::IkeUserCert) {
                            set(&mut data, "usercert", &path);
                        }
                        if let Some(path) = path(FileField::IkeUserKey) {
                            set(&mut data, "userkey", &path);
                        }
                        key_password(
                            "userkey-password-flags",
                            "userkey-password",
                            &mut data,
                            &mut secrets,
                        );
                    }
                    // strongswan takes the PSK as the `password` secret.
                    IkeAuth::Psk => {
                        set(&mut data, "method", "psk");
                        set(&mut data, "password-flags", FLAG_KEPT);
                        secrets.insert("password".to_owned(), self.psk.unsecure().to_owned());
                    }
                }
                if self.advanced && (!self.ike.trim().is_empty() || !self.esp.trim().is_empty()) {
                    set(&mut data, "proposal", "yes");
                    set(&mut data, "ike", self.ike.trim());
                    set(&mut data, "esp", self.esp.trim());
                }
            }

            // The secrets (cookie, gateway, certificate hash) come only from signing in.
            Kind::OpenConnect => {
                set(&mut data, "gateway", server);
                set(&mut data, "protocol", OC_PROTOCOLS[self.oc_protocol]);
                set(&mut data, "authtype", "password");
                // Not saved: with system-owned flags NetworkManager drops what the agent
                // returns after signing in.
                for key in OC_SECRET_FLAGS {
                    set(&mut data, key, "2");
                }
            }

            Kind::WireGuard | Kind::OpenVpn => return Err("not a form of its own".to_owned()),
        }

        Ok((data, secrets))
    }

    /// The new profile as `AddConnection` takes it.
    fn settings(&self) -> Result<RawSettings, String> {
        let (data, secrets) = self.vpn_values()?;
        let owned = |value: Value<'_>| backend::owned(value).map_err(|why| why.to_string());
        let mut vpn = section([("service-type", Value::from(self.kind.service()))])
            .map_err(|why| why.to_string())?;
        vpn.insert("data".into(), owned(Value::from(data))?);
        if !secrets.is_empty() {
            vpn.insert("secrets".into(), owned(Value::from(secrets))?);
        }

        let auto = || section([("method", Value::from("auto"))]).map_err(|why| why.to_string());
        let mut settings = RawSettings::new();
        if self.kind == Kind::OpenConnect && !self.user.trim().is_empty() {
            let data = HashMap::from([(OC_USER_KEY.to_owned(), self.user.trim().to_owned())]);
            settings.insert(
                "user".to_owned(),
                section([("data", Value::from(data))]).map_err(|why| why.to_string())?,
            );
        }
        settings.extend([
            (
                "connection".to_owned(),
                section([
                    ("type", Value::from("vpn")),
                    ("id", Value::from(self.name.trim())),
                    ("uuid", Value::from(uuid::Uuid::new_v4().to_string())),
                    ("autoconnect", Value::from(false)),
                ])
                .map_err(|why| why.to_string())?,
            ),
            ("vpn".to_owned(), vpn),
            ("ipv4".to_owned(), auto()?),
            ("ipv6".to_owned(), auto()?),
        ]);
        Ok(settings)
    }

    pub fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let editing = self.target.is_some() || self.loading;
        let mut dialog = widget::dialog()
            .title(if editing {
                fl!("vpn-plugin")
            } else {
                fl!("vpn-add")
            })
            .icon(icon::from_name("network-vpn-symbolic").size(64))
            .secondary_action(widget::button::standard(fl!("cancel")).on_press(Message::Cancel));

        if self.loading {
            return dialog.into();
        }

        // An existing profile keeps its type.
        let kind_index = Kind::ALL.iter().position(|kind| *kind == self.kind);
        let kind: Element<'_, Message> = if editing {
            widget::text::body(self.kind.label()).into()
        } else {
            widget::dropdown(self.kinds.as_slice(), kind_index, Message::Kind).into()
        };
        let mut content = widget::column::with_capacity(6)
            .spacing(spacing.space_s)
            .push(widget::list_column().add(settings::item(fl!("vpn-add", "type"), kind)));

        let mut primary = None;
        match self.kind {
            Kind::WireGuard => {
                content = content.push(widget::text::body(fl!("vpn-add", "wireguard-note")));
                primary = Some(
                    widget::button::suggested(fl!("vpn-add", "next"))
                        .on_press(Message::Continue(Kind::WireGuard)),
                );
            }
            Kind::OpenVpn => {
                content = content.push(widget::text::body(fl!("vpn-add", "openvpn-note")));
                primary = Some(
                    widget::button::suggested(fl!("vpn-add", "choose-file"))
                        .on_press(Message::Continue(Kind::OpenVpn)),
                );
            }
            _ if self.plugin_missing() => {
                let label = self.kind.label();
                content = content
                    .push(widget::text::body(fl!(
                        "vpn-add",
                        "missing",
                        kind = label.as_str()
                    )))
                    .push(
                        widget::button::standard(if self.installing {
                            fl!("vpn-add", "installing")
                        } else {
                            fl!("vpn-add", "install", kind = label.as_str())
                        })
                        .leading_icon(icon::from_name("system-software-install-symbolic"))
                        .on_press_maybe((!self.installing).then_some(Message::Install)),
                    );
            }
            _ => {
                content = self.form_view(content);
                primary = Some(
                    widget::button::suggested(if editing {
                        fl!("save")
                    } else {
                        fl!("vpn-add", "create")
                    })
                    .on_press_maybe(
                        (self.check().is_ok() && !self.busy).then_some(Message::Create),
                    ),
                );
            }
        }

        let problem_text = match self.check() {
            Err(Problem::Server) if !self.plugin_missing() => Some(fl!("vpn-add-error", "server")),
            Err(Problem::IkePsk) if !self.plugin_missing() => {
                Some(fl!("vpn-add-error", "ike-psk", length = IKE_PSK_MIN))
            }
            _ => None,
        };
        if let Some(message) = problem_text.or_else(|| self.error.clone()) {
            content = content.push(error_text(message));
        }

        dialog = dialog.control(
            widget::scrollable(content)
                .apply(widget::container)
                .max_height(480.0),
        );
        if let Some(primary) = primary {
            dialog = dialog.primary_action(primary);
        }
        dialog.into()
    }

    fn form_view<'a>(
        &'a self,
        content: widget::Column<'a, Message, cosmic::Theme>,
    ) -> widget::Column<'a, Message, cosmic::Theme> {
        let text = |label: String,
                    value: &'a str,
                    placeholder: &'static str,
                    message: fn(String) -> Message| {
            settings::item(
                label,
                widget::text_input(placeholder, value)
                    .on_input(message)
                    .width(Length::Fixed(260.0)),
            )
        };

        let main = widget::list_column()
            .add(text(fl!("vpn-add", "name"), &self.name, "", Message::Name))
            .add(text(
                fl!("vpn-add", "server"),
                &self.server,
                "vpn.example.com",
                Message::Server,
            ));

        let mut content = content.push(main);

        let user_and_password = |with_user: bool| {
            let mut list = widget::list_column();
            if with_user {
                list = list.add(text(fl!("vpn-add", "user"), &self.user, "", Message::User));
            }
            list = list
                .add(
                    settings::item::builder(fl!("vpn-add", "keep-password")).radio(
                        true,
                        Some(self.keep_password),
                        Message::KeepPassword,
                    ),
                )
                .add(
                    settings::item::builder(fl!("vpn-add", "ask-password")).radio(
                        false,
                        Some(self.keep_password),
                        Message::KeepPassword,
                    ),
                );
            if self.keep_password {
                list = list.add(self.secret_row(fl!("vpn-add", "password"), Secret::Password));
            }
            list
        };

        match self.kind {
            Kind::L2tp => {
                content = content.push(user_and_password(true));
                let mut ipsec = widget::list_column().add(settings::item(
                    fl!("vpn-add", "ipsec"),
                    widget::dropdown(
                        self.ipsec_choices.as_slice(),
                        Some(self.ipsec_auth as usize),
                        Message::IpsecAuth,
                    ),
                ));
                ipsec = match self.ipsec_auth {
                    IpsecAuth::Psk => {
                        ipsec.add(self.secret_row(fl!("vpn-add", "psk-value"), Secret::Psk))
                    }
                    IpsecAuth::Certificate => ipsec
                        .add(self.file_row(fl!("vpn-add", "ca-cert"), FileField::MachineCa))
                        .add(self.file_row(fl!("vpn-add", "machine-cert"), FileField::MachineCert))
                        .add(self.file_row(fl!("vpn-add", "key"), FileField::MachineKey))
                        .add(self.secret_row(fl!("vpn-add", "key-password"), Secret::KeyPassword)),
                };
                content = content.push(ipsec).push(self.advanced_view(true));
            }

            Kind::Sstp => {
                content = content.push(user_and_password(true));
                let mut server = widget::list_column();
                if !self.ignore_cert {
                    server =
                        server.add(self.file_row(fl!("vpn-add", "ca-cert"), FileField::SstpCa));
                }
                server = server.add(
                    settings::item::builder(fl!("vpn-add", "ignore-cert"))
                        .toggler(self.ignore_cert, Message::IgnoreCert),
                );
                content = content.push(server);
                if self.ignore_cert {
                    content = content.push(error_text(fl!("vpn-add", "ignore-cert-warning")));
                } else {
                    content = content.push(widget::text::caption(fl!("vpn-add", "system-ca")));
                }
            }

            Kind::Ikev2 => {
                content = content.push(widget::list_column().add(settings::item(
                    fl!("vpn-add", "sign-in"),
                    widget::dropdown(
                        self.ike_choices.as_slice(),
                        Some(self.ike_auth as usize),
                        Message::IkeAuth,
                    ),
                )));
                content = match self.ike_auth {
                    IkeAuth::Eap => content.push(user_and_password(true)),
                    IkeAuth::Certificate => content.push(
                        widget::list_column()
                            .add(self.file_row(fl!("vpn-add", "user-cert"), FileField::IkeUserCert))
                            .add(self.file_row(fl!("vpn-add", "key"), FileField::IkeUserKey))
                            .add(
                                self.secret_row(
                                    fl!("vpn-add", "key-password"),
                                    Secret::KeyPassword,
                                ),
                            ),
                    ),
                    IkeAuth::Psk => content.push(
                        widget::list_column()
                            .add(self.secret_row(fl!("vpn-add", "psk-value"), Secret::Psk)),
                    ),
                };
                content = content
                    .push(widget::list_column().add(
                        self.file_row(fl!("vpn-add", "server-cert"), FileField::IkeServerCert),
                    ))
                    .push(widget::text::caption(fl!("vpn-add", "system-ca")))
                    .push(self.advanced_view(false));
            }

            Kind::OpenConnect => {
                content = content
                    .push(
                        widget::list_column()
                            .add(settings::item(
                                fl!("vpn-add", "protocol"),
                                widget::dropdown(
                                    self.oc_choices.as_slice(),
                                    Some(self.oc_protocol),
                                    Message::OcProtocol,
                                ),
                            ))
                            .add(text(fl!("vpn-add", "user"), &self.user, "", Message::User)),
                    )
                    .push(widget::text::caption(fl!("vpn-add", "openconnect-note")));
            }

            Kind::WireGuard | Kind::OpenVpn => (),
        }

        if !self.secrets_known {
            content = content.push(widget::text::caption(fl!("vpn-add", "secrets-unread")));
        }

        content
    }

    fn advanced_view(&self, l2tp: bool) -> Element<'_, Message> {
        let mut list = widget::list_column().add(
            settings::item::builder(fl!("vpn-add", "advanced"))
                .toggler(self.advanced, Message::Advanced),
        );
        if self.advanced {
            let placeholder = if l2tp {
                ("aes256-sha2_256-modp2048", "aes256-sha2_256")
            } else {
                ("aes256-sha256-modp2048", "aes256-sha256")
            };
            list = list
                .add(settings::item(
                    fl!("vpn-add", "ike"),
                    widget::text_input(placeholder.0, self.ike.as_str())
                        .on_input(Message::Ike)
                        .width(Length::Fixed(260.0)),
                ))
                .add(settings::item(
                    fl!("vpn-add", "esp"),
                    widget::text_input(placeholder.1, self.esp.as_str())
                        .on_input(Message::Esp)
                        .width(Length::Fixed(260.0)),
                ));
        }
        list.into()
    }

    fn secret_row(&self, label: String, which: Secret) -> Element<'_, Message> {
        let input = widget::text_input::secure_input(
            "",
            self.secret(which).unsecure(),
            Some(Message::ToggleSecret(which)),
            self.hidden[which as usize],
        )
        .width(Length::Fixed(260.0));
        // An input without `on_input` is locked: unread secrets are not the form's to change.
        let input = if self.secrets_known {
            input.on_input(move |value| Message::Secret(which, SecureString::from(value)))
        } else {
            input
        };

        settings::item(label, input).into()
    }

    fn file_row(&self, label: String, field: FileField) -> Element<'_, Message> {
        let name = self
            .file(field)
            .and_then(|path| path.file_name())
            .map_or_else(
                || fl!("vpn-add", "no-file"),
                |name| name.to_string_lossy().into_owned(),
            );

        let mut row = widget::row::with_capacity(3)
            .push(widget::text::body(name))
            .push(
                widget::button::standard(fl!("vpn-add", "choose"))
                    .on_press(Message::PickFile(field)),
            )
            .spacing(cosmic::theme::spacing().space_xxs)
            .align_y(Alignment::Center);
        if self.file(field).is_some() {
            row = row.push(
                widget::button::icon(icon::from_name("edit-clear-symbolic"))
                    .on_press(Message::ClearFile(field)),
            );
        }

        settings::item(label, row).into()
    }
}

fn error_text<'a>(message: String) -> Element<'a, Message> {
    widget::text::body(message)
        .class(cosmic::theme::Text::Color(
            cosmic::theme::active()
                .cosmic()
                .destructive_text_color()
                .into(),
        ))
        .into()
}

fn pick_file(field: FileField) -> Task<Message> {
    let dir = dirs::home_dir().unwrap_or_default();
    cosmic::dialog::file_chooser::open::Dialog::new()
        .directory(dir)
        .title(fl!("vpn-add", "choose-file-title"))
        .open_file()
        .apply(cosmic::task::future)
        .map(move |result| match result {
            Ok(response) => Message::File(field, response.url().to_file_path().ok()),
            Err(cosmic::dialog::file_chooser::Error::Cancelled) => Message::File(field, None),
            Err(why) => {
                tracing::error!(%why, "file chooser failed");
                Message::File(field, None)
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(settings: &RawSettings) -> HashMap<String, String> {
        let value = settings["vpn"]["data"].try_clone().unwrap();
        HashMap::<String, String>::try_from(value).unwrap()
    }

    fn secrets(settings: &RawSettings) -> HashMap<String, String> {
        settings["vpn"]
            .get("secrets")
            .map(|value| HashMap::<String, String>::try_from(value.try_clone().unwrap()).unwrap())
            .unwrap_or_default()
    }

    fn editor(kind: Kind) -> Editor {
        Editor {
            kind,
            installed: vec!["l2tp".into(), "sstp".into(), "strongswan".into()],
            name: "Office".into(),
            server: "vpn.example.com".into(),
            user: "anna".into(),
            password: SecureString::from("secret".to_owned()),
            ..Editor::default()
        }
    }

    #[test]
    fn l2tp_keeps_the_psk_in_the_profile() {
        let mut form = editor(Kind::L2tp);
        assert_eq!(form.check(), Err(Problem::Missing));
        form.psk = SecureString::from("shared".to_owned());
        assert_eq!(form.check(), Ok(()));

        let settings = form.settings().unwrap();
        let data = data(&settings);
        assert_eq!(data["gateway"], "vpn.example.com");
        assert_eq!(data["ipsec-enabled"], "yes");
        assert_eq!(data["machine-auth-type"], "psk");
        assert_eq!(data["ipsec-psk-flags"], FLAG_KEPT);
        assert_eq!(data["password-flags"], FLAG_KEPT);
        assert_eq!(data["machine-certpass-flags"], FLAG_NOT_REQUIRED);
        assert_eq!(data["user-certpass-flags"], FLAG_NOT_REQUIRED);
        let secrets = secrets(&settings);
        assert_eq!(secrets["ipsec-psk"], "shared");
        assert_eq!(secrets["password"], "secret");
    }

    #[test]
    fn an_asked_password_is_not_stored() {
        let mut form = editor(Kind::Sstp);
        form.keep_password = false;
        let settings = form.settings().unwrap();
        assert_eq!(data(&settings)["password-flags"], FLAG_ASKED);
        assert!(!secrets(&settings).contains_key("password"));
    }

    #[test]
    fn sstp_server_check() {
        let mut form = editor(Kind::Sstp);
        form.ignore_cert = true;
        form.files
            .insert(FileField::SstpCa, PathBuf::from("/tmp/ca.pem"));
        let data = data(&form.settings().unwrap());
        assert_eq!(data["ignore-cert-warn"], "yes");
        assert!(!data.contains_key("ca-cert"));
    }

    #[test]
    fn ikev2_methods() {
        let mut form = editor(Kind::Ikev2);
        let data_eap = data(&form.settings().unwrap());
        assert_eq!(data_eap["method"], "eap");
        assert_eq!(data_eap["address"], "vpn.example.com");
        assert!(!data_eap.contains_key("certificate"));

        form.ike_auth = IkeAuth::Psk;
        form.psk = SecureString::from("too short".to_owned());
        assert_eq!(form.check(), Err(Problem::IkePsk));
        form.psk = SecureString::from("a".repeat(IKE_PSK_MIN));
        assert_eq!(form.check(), Ok(()));
        let settings = form.settings().unwrap();
        assert_eq!(data(&settings)["method"], "psk");
        assert_eq!(secrets(&settings)["password"], "a".repeat(IKE_PSK_MIN));

        form.ike_auth = IkeAuth::Certificate;
        assert_eq!(form.check(), Err(Problem::Missing));
        form.files
            .insert(FileField::IkeUserCert, PathBuf::from("/c.pem"));
        form.files
            .insert(FileField::IkeUserKey, PathBuf::from("/k.pem"));
        form.key_password = SecureString::from(String::new());
        let data = data(&form.settings().unwrap());
        assert_eq!(data["userkey-password-flags"], FLAG_NOT_REQUIRED);
        assert_eq!(data["password-flags"], FLAG_NOT_REQUIRED);
        assert_eq!(data["usercert"], "/c.pem");
    }

    fn target() -> Target {
        Target {
            uuid: Arc::from("u"),
            path: OwnedObjectPath::try_from("/x").unwrap(),
        }
    }

    #[test]
    fn a_profile_reads_back_into_the_same_form() {
        for kind in [Kind::L2tp, Kind::Sstp, Kind::Ikev2] {
            let mut form = editor(kind);
            form.psk = SecureString::from("a".repeat(IKE_PSK_MIN));
            form.advanced = true;
            form.ike = "aes256-sha256-modp2048".into();
            let (data, secrets) = form.vpn_values().unwrap();

            let loaded = loaded(
                kind,
                target(),
                "Office".into(),
                &data,
                &secrets,
                &HashMap::new(),
            )
            .unwrap();
            let mut again = Editor::default();
            again.fill_from(loaded);
            assert_eq!(again.vpn_values().unwrap(), (data, secrets), "{kind:?}");
        }
    }

    #[test]
    fn what_the_form_cannot_show_is_left_to_the_plugin_dialog() {
        let data = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let none = HashMap::new();
        assert!(
            loaded(
                Kind::L2tp,
                target(),
                "x".into(),
                &data(&[("gateway", "g")]),
                &none,
                &none
            )
            .is_none()
        );
        assert!(
            loaded(
                Kind::Sstp,
                target(),
                "x".into(),
                &data(&[("connection-type", "tls")]),
                &none,
                &none
            )
            .is_none()
        );
        assert!(
            loaded(
                Kind::Ikev2,
                target(),
                "x".into(),
                &data(&[("method", "agent")]),
                &none,
                &none
            )
            .is_none()
        );
    }

    #[test]
    fn a_save_keeps_keys_the_form_does_not_write() {
        let form = editor(Kind::L2tp);
        let mut existing = RawSettings::new();
        existing.insert(
            "vpn".into(),
            HashMap::from([(
                "data".to_owned(),
                backend::owned(Value::from(HashMap::from([
                    ("mru".to_owned(), "1400".to_owned()),
                    ("ipsec-ike".to_owned(), "old".to_owned()),
                ])))
                .unwrap(),
            )]),
        );
        let (data, secrets) = form.vpn_values().unwrap();
        let merged = merge(existing, Kind::L2tp, "Office", "", data, Some(secrets)).unwrap();
        let data = super::tests::data(&merged);
        assert_eq!(data["mru"], "1400");
        assert!(!data.contains_key("ipsec-ike"));
        assert_eq!(data["gateway"], "vpn.example.com");
    }

    #[test]
    fn openconnect_keeps_its_user_outside_vpn_data() {
        let mut form = editor(Kind::OpenConnect);
        form.oc_protocol = 1;
        let settings = form.settings().unwrap();
        let data = data(&settings);
        assert_eq!(data["protocol"], "gp");
        assert_eq!(data["gateway"], "vpn.example.com");
        assert_eq!(data["authtype"], "password");
        for key in OC_SECRET_FLAGS {
            assert_eq!(data[key], "2");
        }
        assert!(!data.contains_key("user"));
        assert!(secrets(&settings).is_empty());
        let user = user_data_of(&settings);
        assert_eq!(user[OC_USER_KEY], "anna");

        let (vpn_data, vpn_secrets) = form.vpn_values().unwrap();
        let loaded = loaded(
            Kind::OpenConnect,
            target(),
            "Office".into(),
            &vpn_data,
            &vpn_secrets,
            &user,
        )
        .unwrap();
        let mut again = Editor::default();
        again.fill_from(loaded);
        assert_eq!(again.user, "anna");
        assert_eq!(again.oc_protocol, 1);

        // A pin the applet keeps in user.data survives an edit.
        let mut existing = settings.clone();
        existing.get_mut("user").unwrap().insert(
            "data".into(),
            backend::owned(Value::from(HashMap::from([
                (OC_USER_KEY.to_owned(), "anna".to_owned()),
                (
                    "fun.wmde.openconnect-servercert".to_owned(),
                    "pin-sha256:x".to_owned(),
                ),
            ])))
            .unwrap(),
        );
        let merged = merge(
            existing,
            Kind::OpenConnect,
            "Office",
            "boris",
            vpn_data,
            None,
        )
        .unwrap();
        let user = user_data_of(&merged);
        assert_eq!(user[OC_USER_KEY], "boris");
        assert_eq!(user["fun.wmde.openconnect-servercert"], "pin-sha256:x");
    }

    #[test]
    fn servers_have_no_blanks() {
        let mut form = editor(Kind::Sstp);
        form.server = "vpn example".into();
        assert_eq!(form.check(), Err(Problem::Server));
    }
}
