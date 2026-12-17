// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: VPN connections of NetworkManager plugins - OpenVPN, openconnect, vpnc, L2TP, ... - set
//! up without nm-connection-editor. Their own settings come only from a file, through the
//! plugin's importer; the dialog changes the name, the user name and whether the password is
//! kept, and replaces the plugin's settings from a new file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cosmic::iced::Length;
use cosmic::widget::{self, icon, settings};
use cosmic::{Apply, Element, Task};
use nmrs::NetworkManager;
use nmrs::raw::zbus;
use nmrs::raw::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::super::backend::{self, RawSettings};

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const NM_SETTINGS_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";

/// Where VPN plugins describe themselves; `name=` is the type `nmcli connection import` takes.
const PLUGIN_DIR: &str = "/usr/lib/NetworkManager/VPN";

/// `password-flags` values: kept in the profile by NetworkManager, as a Wi-Fi password is, or
/// asked for every time. `1` (kept by an agent in its keyring) reads as kept.
const FLAG_KEPT: &str = "0";
const FLAG_NOT_SAVED: &str = "2";
const FLAG_NOT_REQUIRED: &str = "4";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordMode {
    Kept,
    Asked,
}

#[derive(Clone, Debug)]
pub struct Loaded {
    path: OwnedObjectPath,
    service_type: String,
    name: String,
    username_key: Option<&'static str>,
    username: String,
    password: Option<PasswordMode>,
}

#[derive(Clone, Debug)]
pub enum Message {
    Loaded(Result<Box<Loaded>, String>),
    Name(String),
    Username(String),
    Password(PasswordMode),
    Replace,
    Replaced(Result<(), String>),
    Save,
    Saved(Result<(), String>),
    Cancel,
}

#[derive(Debug)]
pub struct Editor {
    uuid: Arc<str>,
    loaded: Option<Loaded>,
    name: String,
    username: String,
    password: Option<PasswordMode>,
    busy: bool,
    error: Option<String>,
}

/// Opens the dialog on an existing profile.
pub fn open(nm: NetworkManager, uuid: Arc<str>) -> (Editor, Task<Message>) {
    let editor = Editor {
        uuid: uuid.clone(),
        loaded: None,
        name: String::new(),
        username: String::new(),
        password: None,
        busy: true,
        error: None,
    };
    let task =
        cosmic::task::future(async move { Message::Loaded(load(&nm, &uuid).await.map(Box::new)) });
    (editor, task)
}

/// Handles a dialog message. `editor` becomes `None` when the dialog closes; `Saved(Ok)` and
/// `Replaced(Ok)` also reach the page, which reads its list again.
pub fn update(
    editor: &mut Option<Editor>,
    nm: Option<&NetworkManager>,
    message: Message,
) -> Task<Message> {
    let Some(state) = editor.as_mut() else {
        return Task::none();
    };

    match message {
        Message::Loaded(Ok(loaded)) => {
            state.name.clone_from(&loaded.name);
            state.username.clone_from(&loaded.username);
            state.password = loaded.password;
            state.loaded = Some(*loaded);
            state.busy = false;
        }
        Message::Loaded(Err(why)) => {
            tracing::error!(why, "failed to read the VPN connection");
            state.busy = false;
            state.error = Some(fl!("vpn-plugin-error", "load"));
        }
        Message::Name(name) => state.name = name,
        Message::Username(name) => state.username = name,
        Message::Password(mode) => state.password = Some(mode),

        Message::Replace => {
            let Some(nm) = nm.cloned() else {
                return Task::none();
            };
            let uuid = state.uuid.clone();
            return pick_file().then(move |file| {
                let nm = nm.clone();
                let uuid = uuid.clone();
                async move {
                    match file {
                        Some(file) => Message::Replaced(replace(&nm, &uuid, &file).await),
                        None => Message::Replaced(Ok(())),
                    }
                }
                .apply(cosmic::task::future)
            });
        }
        Message::Replaced(Ok(())) => {
            // The file may have brought other flags: show the profile as it is now.
            state.error = None;
            if let Some(nm) = nm.cloned() {
                state.busy = true;
                let uuid = state.uuid.clone();
                return cosmic::task::future(async move {
                    Message::Loaded(load(&nm, &uuid).await.map(Box::new))
                });
            }
        }
        Message::Replaced(Err(why)) => {
            tracing::error!(why, "failed to replace the VPN settings from a file");
            state.error = Some(fl!("vpn-plugin-error", "replace"));
        }

        Message::Save => {
            let (Some(nm), Some(loaded), false) = (nm.cloned(), state.loaded.clone(), state.busy)
            else {
                return Task::none();
            };
            if state.name.trim().is_empty() {
                return Task::none();
            }

            state.busy = true;
            state.error = None;
            let uuid = state.uuid.clone();
            let name = state.name.trim().to_owned();
            let username = state.username.trim().to_owned();
            let password = state.password;
            return cosmic::task::future(async move {
                Message::Saved(save(&nm, &uuid, &loaded, name, username, password).await)
            });
        }
        Message::Saved(Ok(())) | Message::Cancel => *editor = None,
        Message::Saved(Err(why)) => {
            tracing::error!(why, "failed to save the VPN connection");
            state.busy = false;
            state.error = Some(fl!("vpn-plugin-error", "save"));
        }
    }

    Task::none()
}

impl Editor {
    pub fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let mut dialog = widget::dialog()
            .title(fl!("vpn-plugin"))
            .icon(icon::from_name("network-vpn-symbolic").size(64))
            .secondary_action(widget::button::standard(fl!("cancel")).on_press(Message::Cancel));

        let Some(loaded) = self.loaded.as_ref() else {
            if let Some(error) = self.error.as_deref() {
                dialog = dialog.body(error);
            }
            return dialog.into();
        };

        let mut list = widget::list_column().add(settings::item(
            fl!("vpn-plugin", "name"),
            widget::text_input("", self.name.as_str())
                .on_input(Message::Name)
                .width(Length::Fixed(240.0)),
        ));

        if loaded.username_key.is_some() {
            list = list.add(settings::item(
                fl!("vpn-plugin", "username"),
                widget::text_input("", self.username.as_str())
                    .on_input(Message::Username)
                    .width(Length::Fixed(240.0)),
            ));
        }

        if let Some(mode) = self.password {
            list = list
                .add(
                    settings::item::builder(fl!("vpn-plugin", "password-kept")).radio(
                        PasswordMode::Kept,
                        Some(mode),
                        Message::Password,
                    ),
                )
                .add(
                    settings::item::builder(fl!("vpn-plugin", "password-asked")).radio(
                        PasswordMode::Asked,
                        Some(mode),
                        Message::Password,
                    ),
                );
        }

        let mut control = widget::column::with_capacity(4)
            .spacing(spacing.space_s)
            .push(list)
            .push(
                widget::button::standard(fl!("vpn-plugin", "replace"))
                    .on_press_maybe((!self.busy).then_some(Message::Replace)),
            )
            .push(widget::text::caption(fl!("vpn-plugin", "replace-note")));

        if let Some(error) = self.error.as_deref() {
            control = control.push(
                widget::text::body(error).class(cosmic::theme::Text::Color(
                    cosmic::theme::active()
                        .cosmic()
                        .destructive_text_color()
                        .into(),
                )),
            );
        }

        dialog
            .control(control)
            .primary_action(widget::button::suggested(fl!("save")).on_press_maybe(
                (!self.busy && !self.name.trim().is_empty()).then_some(Message::Save),
            ))
            .into()
    }
}

/// The `vpn.data` key a plugin keeps the user name under; `None` when it asks at connect time.
fn username_key(service_type: &str) -> Option<&'static str> {
    match service_type.rsplit('.').next().unwrap_or_default() {
        "openvpn" => Some("username"),
        "vpnc" => Some("Xauth username"),
        "pptp" | "l2tp" | "strongswan" | "sstp" | "fortisslvpn" => Some("user"),
        _ => None,
    }
}

/// `vpn.data` keys holding the flags of the user's password, not of a certificate's.
fn is_password_flags(key: &str) -> bool {
    key == "password-flags" || key.ends_with(" password-flags")
}

/// The flags key a plugin reads when the profile has none yet.
fn flags_key(service_type: &str) -> &'static str {
    match service_type.rsplit('.').next().unwrap_or_default() {
        "vpnc" => "Xauth password-flags",
        _ => "password-flags",
    }
}

/// The plugin asks for a user's password: OpenVPN by its connection type, the others when they
/// take a user name.
fn needs_password(service_type: &str, data: &HashMap<String, String>) -> bool {
    match service_type.rsplit('.').next().unwrap_or_default() {
        "openvpn" => data
            .get("connection-type")
            .is_some_and(|kind| kind.contains("password")),
        _ => username_key(service_type).is_some(),
    }
}

fn data_of(settings: &RawSettings) -> HashMap<String, String> {
    settings
        .get("vpn")
        .and_then(|vpn| vpn.get("data"))
        .and_then(|data| data.try_clone().ok())
        .and_then(|data| HashMap::<String, String>::try_from(data).ok())
        .unwrap_or_default()
}

/// The choice the dialog shows; `None` hides it. A profile without flags keeps its password by
/// NetworkManager's default.
fn password_mode(service_type: &str, data: &HashMap<String, String>) -> Option<PasswordMode> {
    let flags = data
        .iter()
        .find(|(key, _)| is_password_flags(key))
        .map(|(_, value)| value.as_str());
    match flags {
        Some(FLAG_NOT_REQUIRED) => None,
        Some(FLAG_NOT_SAVED) => Some(PasswordMode::Asked),
        Some(_) => Some(PasswordMode::Kept),
        None => needs_password(service_type, data).then_some(PasswordMode::Kept),
    }
}

async fn load(nm: &NetworkManager, uuid: &str) -> Result<Loaded, String> {
    let saved = nm
        .get_saved_connection(uuid)
        .await
        .map_err(|why| why.to_string())?;
    let raw = nm
        .get_saved_connection_raw(uuid)
        .await
        .map_err(|why| why.to_string())?;

    let service_type = raw
        .get("vpn")
        .and_then(|vpn| vpn.get("service-type"))
        .and_then(|value| <&str>::try_from(value).ok())
        .unwrap_or_default();
    let data = data_of(&raw);
    let username_key = username_key(service_type);

    Ok(Loaded {
        path: saved.path,
        service_type: service_type.to_owned(),
        name: saved.id,
        username: username_key
            .and_then(|key| data.get(key).cloned())
            .unwrap_or_default(),
        username_key,
        password: password_mode(service_type, &data),
    })
}

async fn save(
    nm: &NetworkManager,
    uuid: &str,
    loaded: &Loaded,
    name: String,
    username: String,
    password: Option<PasswordMode>,
) -> Result<(), String> {
    let mut settings = nm
        .get_saved_connection_raw(uuid)
        .await
        .map_err(|why| why.to_string())?;
    let owned = |value: Value<'_>| backend::owned(value).map_err(|why| why.to_string());

    settings
        .entry("connection".to_owned())
        .or_default()
        .insert("id".into(), owned(Value::from(name))?);

    let mut data = data_of(&settings);
    if let Some(key) = loaded.username_key {
        if username.is_empty() {
            data.remove(key);
        } else {
            data.insert(key.to_owned(), username);
        }
    }

    // The flags are written only when the choice changed: a password NetworkManager keeps
    // (`0`) stays where it is.
    let newly_asked = password == Some(PasswordMode::Asked) && loaded.password != password;
    if password != loaded.password
        && let Some(mode) = password
    {
        let value = match mode {
            PasswordMode::Kept => FLAG_KEPT,
            PasswordMode::Asked => FLAG_NOT_SAVED,
        };
        let mut written = false;
        for (key, flags) in data.iter_mut() {
            if is_password_flags(key) {
                value.clone_into(flags);
                written = true;
            }
        }
        if !written {
            data.insert(flags_key(&loaded.service_type).to_owned(), value.to_owned());
        }
    }

    settings
        .entry("vpn".to_owned())
        .or_default()
        .insert("data".into(), owned(Value::from(data))?);

    // GetSettings carries no secrets, and an Update without secrets keeps the stored ones.
    let proxy = zbus::Proxy::new(
        nm.dbus_connection(),
        NM_DEST,
        loaded.path.clone(),
        NM_SETTINGS_CONNECTION,
    )
    .await
    .map_err(|why| why.to_string())?;
    proxy
        .call_method("Update", &(settings,))
        .await
        .map_err(|why| why.to_string())?;

    // Otherwise Settings' own agent would answer with the kept password and never ask.
    if newly_asked && let Err(why) = backend::nm_secret_agent::delete_secrets(uuid).await {
        tracing::warn!(%why, "failed to forget the kept VPN password");
    }

    Ok(())
}

fn pick_file() -> Task<Option<PathBuf>> {
    let dir = dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_default();
    cosmic::dialog::file_chooser::open::Dialog::new()
        .directory(dir)
        .title(fl!("vpn", "select-file"))
        .open_file()
        .apply(cosmic::task::future)
        .map(|result| match result {
            Ok(response) => response.url().to_file_path().ok(),
            Err(cosmic::dialog::file_chooser::Error::Cancelled) => None,
            Err(why) => {
                tracing::error!(%why, "file chooser failed");
                None
            }
        })
}

/// Keeps the user's part of the old `vpn.data` in the new one: the user name when the file has
/// none, and the password flags always.
fn carry_over(
    new: &mut HashMap<String, String>,
    old: &HashMap<String, String>,
    service_type: &str,
) {
    for (key, value) in old {
        let user_name = username_key(service_type) == Some(key.as_str());
        if (user_name && !new.contains_key(key)) || is_password_flags(key) {
            new.insert(key.clone(), value.clone());
        }
    }
}

/// The `name=` of every installed plugin, in file order.
pub fn plugin_names() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(PLUGIN_DIR) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "name"))
        .collect();
    files.sort();
    files
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter_map(|text| plugin_name(&text))
        .collect()
}

/// `name=` of the `[VPN Connection]` group of a plugin's `.name` file.
fn plugin_name(text: &str) -> Option<String> {
    let mut in_group = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_group = line == "[VPN Connection]";
        } else if in_group && let Some(name) = line.strip_prefix("name=") {
            let name = name.trim();
            return (!name.is_empty()).then(|| name.to_owned());
        }
    }
    None
}

/// The uuid in nmcli's "Connection 'NAME' (UUID) successfully added."
fn added_uuid(output: &str) -> Option<String> {
    let start = output.rfind('(')? + 1;
    let end = start + output[start..].find(')')?;
    let uuid = &output[start..end];
    uuid::Uuid::parse_str(uuid).ok().map(|_| uuid.to_owned())
}

/// Imports a file with the importer of each installed plugin in turn until one takes it.
/// Returns the uuid of the new profile.
pub async fn import(file: &Path) -> Result<String, String> {
    let names = plugin_names();
    if names.is_empty() {
        return Err("no VPN plugin is installed".to_owned());
    }

    let mut refusals = Vec::new();
    for name in names {
        let output = tokio::process::Command::new("nmcli")
            .args(["connection", "import", "type", &name, "file"])
            .arg(file)
            .output()
            .await
            .map_err(|why| format!("cannot run nmcli: {why}"))?;

        if output.status.success()
            && let Some(uuid) = added_uuid(&String::from_utf8_lossy(&output.stdout))
        {
            return Ok(uuid);
        }
        refusals.push(format!(
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Err(refusals.join("; "))
}

/// Takes the plugin's settings of `file` into the profile `uuid`: the file is imported as a new
/// profile, its `vpn` section and secrets move into the old one, and the new one goes. The name,
/// the IP settings and everything else of the old profile stay.
async fn replace(nm: &NetworkManager, uuid: &str, file: &Path) -> Result<(), String> {
    let new_uuid = import(file).await?;
    let result = take_vpn_section(nm, uuid, &new_uuid).await;

    match nm.get_saved_connection(&new_uuid).await {
        Ok(new) => {
            if let Err(why) = backend::delete_connection(nm, &new.path).await {
                tracing::error!(%why, "failed to remove the imported copy");
            }
        }
        Err(why) => tracing::error!(%why, "the imported copy is gone"),
    }

    result
}

async fn take_vpn_section(nm: &NetworkManager, uuid: &str, from: &str) -> Result<(), String> {
    let source = nm
        .get_saved_connection(from)
        .await
        .map_err(|why| why.to_string())?;
    let mut source_settings = nm
        .get_saved_connection_raw(from)
        .await
        .map_err(|why| why.to_string())?;

    let proxy = zbus::Proxy::new(
        nm.dbus_connection(),
        NM_DEST,
        source.path,
        NM_SETTINGS_CONNECTION,
    )
    .await
    .map_err(|why| why.to_string())?;
    // A plugin keeps no secret in the profile when they are the agent's: nothing to carry.
    let secrets: RawSettings = proxy
        .call("GetSecrets", &("vpn",))
        .await
        .unwrap_or_default();

    let mut vpn: HashMap<String, OwnedValue> = source_settings
        .remove("vpn")
        .ok_or_else(|| "the import made no VPN".to_owned())?;
    if let Some(stored) = secrets.get("vpn").and_then(|vpn| vpn.get("secrets")) {
        vpn.insert(
            "secrets".into(),
            stored.try_clone().map_err(|why| why.to_string())?,
        );
    }

    let target = nm
        .get_saved_connection(uuid)
        .await
        .map_err(|why| why.to_string())?;
    let mut settings = nm
        .get_saved_connection_raw(uuid)
        .await
        .map_err(|why| why.to_string())?;

    // The user name and the password choice belong to the user, not to the file.
    let service_type = vpn
        .get("service-type")
        .and_then(|value| <&str>::try_from(value).ok())
        .unwrap_or_default()
        .to_owned();
    let mut data = vpn
        .get("data")
        .and_then(|data| data.try_clone().ok())
        .and_then(|data| HashMap::<String, String>::try_from(data).ok())
        .unwrap_or_default();
    carry_over(&mut data, &data_of(&settings), &service_type);
    vpn.insert(
        "data".into(),
        backend::owned(Value::from(data)).map_err(|why| why.to_string())?,
    );

    settings.insert("vpn".into(), vpn);

    let proxy = zbus::Proxy::new(
        nm.dbus_connection(),
        NM_DEST,
        target.path,
        NM_SETTINGS_CONNECTION,
    )
    .await
    .map_err(|why| why.to_string())?;
    proxy
        .call_method("Update", &(settings,))
        .await
        .map_err(|why| why.to_string())?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_names_come_from_the_vpn_group() {
        let text = "[VPN Connection]\nname=openvpn\nservice=org.freedesktop.NetworkManager.openvpn\n\n[GNOME]\nname=ignored\n";
        assert_eq!(plugin_name(text).as_deref(), Some("openvpn"));
        assert_eq!(plugin_name("[GNOME]\nname=x\n"), None);
        assert_eq!(plugin_name("[VPN Connection]\nname=\n"), None);
    }

    #[test]
    fn nmcli_output_gives_the_uuid() {
        assert_eq!(
            added_uuid(
                "Connection 'office (vpn)' (2d0e4a5c-6f0b-4f6e-9a39-1b2c3d4e5f60) successfully added.\n"
            )
            .as_deref(),
            Some("2d0e4a5c-6f0b-4f6e-9a39-1b2c3d4e5f60")
        );
        assert_eq!(added_uuid("Error: failed"), None);
    }

    const OPENVPN: &str = "org.freedesktop.NetworkManager.openvpn";

    fn data(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn password_flags() {
        let mode = |pairs: &[(&str, &str)]| password_mode(OPENVPN, &data(pairs));
        assert_eq!(mode(&[("password-flags", "0")]), Some(PasswordMode::Kept));
        assert_eq!(mode(&[("password-flags", "1")]), Some(PasswordMode::Kept));
        assert_eq!(
            password_mode(
                "org.freedesktop.NetworkManager.vpnc",
                &data(&[("Xauth password-flags", "2")])
            ),
            Some(PasswordMode::Asked)
        );
        assert_eq!(mode(&[("password-flags", "4")]), None);
        // No flags: a password connection keeps it by default, a certificate one has none.
        assert_eq!(
            mode(&[("connection-type", "password")]),
            Some(PasswordMode::Kept)
        );
        assert_eq!(mode(&[("connection-type", "tls")]), None);
        assert_eq!(
            mode(&[("connection-type", "tls"), ("cert-pass-flags", "2")]),
            None
        );
    }

    #[test]
    fn a_replacement_keeps_the_users_part() {
        let mut new = data(&[("remote", "b:1"), ("password-flags", "1")]);
        let old = data(&[
            ("remote", "a:1"),
            ("username", "tester"),
            ("password-flags", "2"),
        ]);
        carry_over(&mut new, &old, OPENVPN);
        assert_eq!(
            new,
            data(&[
                ("remote", "b:1"),
                ("username", "tester"),
                ("password-flags", "2")
            ])
        );

        let mut new = data(&[("username", "from-file")]);
        carry_over(&mut new, &data(&[("username", "tester")]), OPENVPN);
        assert_eq!(new, data(&[("username", "from-file")]));
    }

    #[test]
    fn user_name_keys() {
        assert_eq!(
            username_key("org.freedesktop.NetworkManager.openvpn"),
            Some("username")
        );
        assert_eq!(
            username_key("org.freedesktop.NetworkManager.vpnc"),
            Some("Xauth username")
        );
        assert_eq!(
            username_key("org.freedesktop.NetworkManager.l2tp"),
            Some("user")
        );
        assert_eq!(
            username_key("org.freedesktop.NetworkManager.openconnect"),
            None
        );
    }
}
