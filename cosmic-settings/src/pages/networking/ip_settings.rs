// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: the "Edit IP settings" dialog for a saved NetworkManager profile.
//!
//! Upstream hands profile editing to the external `nm-connection-editor`. This module edits the
//! `ipv4` and `ipv6` sections in place: automatic (DHCP) or manual address, subnet mask or
//! prefix length, gateway and two name servers per family. A family the user did not touch is
//! written back exactly as it was read.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use cosmic::iced::Length;
use cosmic::widget::{self, icon, settings};
use cosmic::{Apply, Element, Task};
use nmrs::NetworkManager;
use nmrs::models::{IpMethod, IpSettings};
use nmrs::raw::zbus;
use nmrs::raw::zvariant::{OwnedObjectPath, OwnedValue, Value};

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const NM_SETTINGS_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const NM_ACTIVE_CONNECTION: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";

/// Keys of an `ipv4` / `ipv6` section that the dialog owns. Everything else in the section
/// (routes, DHCP options, search domains, ...) is carried over untouched.
const OWNED_KEYS: [&str; 5] = ["addresses", "address-data", "gateway", "dns", "dns-data"];

type Settings = HashMap<String, HashMap<String, OwnedValue>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    fn section(self) -> &'static str {
        match self {
            Self::V4 => "ipv4",
            Self::V6 => "ipv6",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::V4 => "IPv4",
            Self::V6 => "IPv6",
        }
    }

    fn max_prefix(self) -> u8 {
        match self {
            Self::V4 => 32,
            Self::V6 => 128,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Address,
    Prefix,
    Gateway,
    Dns1,
    Dns2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Assignment {
    Automatic,
    Manual,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FamilyForm {
    enabled: bool,
    address: String,
    prefix: String,
    gateway: String,
    dns1: String,
    dns2: String,
}

impl FamilyForm {
    fn field_mut(&mut self, field: Field) -> &mut String {
        match field {
            Field::Address => &mut self.address,
            Field::Prefix => &mut self.prefix,
            Field::Gateway => &mut self.gateway,
            Field::Dns1 => &mut self.dns1,
            Field::Dns2 => &mut self.dns2,
        }
    }

    fn field(&self, field: Field) -> &str {
        match field {
            Field::Address => &self.address,
            Field::Prefix => &self.prefix,
            Field::Gateway => &self.gateway,
            Field::Dns1 => &self.dns1,
            Field::Dns2 => &self.dns2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Form {
    assignment: Assignment,
    v4: FamilyForm,
    v6: FamilyForm,
}

impl Form {
    fn family(&self, family: Family) -> &FamilyForm {
        match family {
            Family::V4 => &self.v4,
            Family::V6 => &self.v6,
        }
    }

    fn family_mut(&mut self, family: Family) -> &mut FamilyForm {
        match family {
            Family::V4 => &mut self.v4,
            Family::V6 => &mut self.v6,
        }
    }

    fn is_manual(&self, family: Family) -> bool {
        self.assignment == Assignment::Manual && self.family(family).enabled
    }
}

/// Addresses and name servers past the ones the form shows. Kept on save.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Extra {
    addresses: Vec<(IpAddr, u8)>,
    dns: Vec<IpAddr>,
}

/// A profile as read when the dialog opened.
#[derive(Clone, Debug)]
pub struct Profile {
    uuid: Arc<str>,
    path: OwnedObjectPath,
    name: String,
    form: Form,
    extra: [Extra; 2],
}

#[derive(Clone, Debug)]
pub enum Message {
    Loaded(Result<Arc<Profile>, String>),
    Assignment(Assignment),
    Enable(Family, bool),
    Input(Family, Field, String),
    Save,
    Saved(Result<(), SaveError>),
    Cancel,
}

#[derive(Clone, Debug)]
pub enum SaveError {
    /// The profile was not written.
    Update(String),
    /// The profile was written, but the running connection did not take it.
    Apply(String),
}

#[derive(Debug)]
pub struct Editor {
    profile: Option<Arc<Profile>>,
    form: Form,
    saving: bool,
    error: Option<String>,
}

/// What a save does to one family.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Plan {
    Keep,
    Automatic,
    Manual {
        addresses: Vec<(IpAddr, u8)>,
        gateway: Option<IpAddr>,
        dns: Vec<IpAddr>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    /// A required field is empty. Save is disabled, nothing is shown.
    Missing,
    NoFamily,
    Address(Family),
    Prefix(Family),
    Gateway(Family),
    Dns(Family),
}

/// Reads the profile and opens the dialog.
pub fn open(nm: NetworkManager, uuid: Arc<str>) -> Task<Message> {
    cosmic::task::future(async move {
        let result = nm
            .get_saved_connection(&uuid)
            .await
            .map(|saved| Arc::new(Profile::from_saved(uuid.clone(), &saved)))
            .map_err(|why| why.to_string());

        Message::Loaded(result)
    })
}

/// Handles a dialog message. `editor` becomes `None` when the dialog closes.
pub fn update(
    editor: &mut Option<Editor>,
    nm: Option<&NetworkManager>,
    message: Message,
) -> Task<Message> {
    match message {
        Message::Loaded(Ok(profile)) => {
            *editor = Some(Editor {
                form: profile.form.clone(),
                profile: Some(profile),
                saving: false,
                error: None,
            });
        }

        Message::Loaded(Err(why)) => {
            tracing::error!(why, "failed to read the connection profile");
            *editor = Some(Editor {
                profile: None,
                form: Form {
                    assignment: Assignment::Automatic,
                    v4: FamilyForm::default(),
                    v6: FamilyForm::default(),
                },
                saving: false,
                error: Some(fl!("ip-settings-error", "load")),
            });
        }

        Message::Assignment(assignment) => {
            if let Some(editor) = editor {
                editor.form.assignment = assignment;
                // Manual with no family turned on cannot be saved: start from IPv4.
                if assignment == Assignment::Manual
                    && !editor.form.v4.enabled
                    && !editor.form.v6.enabled
                {
                    editor.form.v4.enabled = true;
                }
            }
        }

        Message::Enable(family, enabled) => {
            if let Some(editor) = editor {
                editor.form.family_mut(family).enabled = enabled;
            }
        }

        Message::Input(family, field, value) => {
            if let Some(editor) = editor {
                *editor.form.family_mut(family).field_mut(field) = value;
            }
        }

        Message::Save => {
            let Some(editor_ref) = editor.as_mut() else {
                return Task::none();
            };

            let Some(profile) = editor_ref.profile.clone() else {
                *editor = None;
                return Task::none();
            };

            let Ok(plans) = editor_ref.validate(&profile) else {
                return Task::none();
            };

            if plans.iter().all(|plan| *plan == Plan::Keep) {
                *editor = None;
                return Task::none();
            }

            let Some(nm) = nm.cloned() else {
                return Task::none();
            };

            editor_ref.saving = true;
            editor_ref.error = None;

            return cosmic::task::future(async move {
                Message::Saved(save(&nm, &profile, &plans).await)
            });
        }

        Message::Saved(Ok(())) => {
            *editor = None;
        }

        Message::Saved(Err(why)) => {
            if let Some(editor) = editor {
                editor.saving = false;
                editor.error = Some(match why {
                    SaveError::Update(why) => {
                        tracing::error!(why, "failed to save the IP settings");
                        fl!("ip-settings-error", "save")
                    }
                    SaveError::Apply(why) => {
                        tracing::error!(why, "failed to apply the IP settings");
                        fl!("ip-settings-error", "apply")
                    }
                });
            }
        }

        Message::Cancel => {
            *editor = None;
        }
    }

    Task::none()
}

impl Editor {
    fn validate(&self, profile: &Profile) -> Result<[Plan; 2], Problem> {
        if self.form.assignment == Assignment::Manual
            && !self.form.v4.enabled
            && !self.form.v6.enabled
        {
            return Err(Problem::NoFamily);
        }

        Ok([
            plan(Family::V4, &self.form, &profile.form, &profile.extra[0])?,
            plan(Family::V6, &self.form, &profile.form, &profile.extra[1])?,
        ])
    }

    pub fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();

        let mut dialog = widget::dialog()
            .title(fl!("ip-settings"))
            .icon(icon::from_name("preferences-system-network-symbolic").size(64))
            .secondary_action(widget::button::standard(fl!("cancel")).on_press(Message::Cancel));

        let Some(profile) = self.profile.as_ref() else {
            if let Some(error) = self.error.as_deref() {
                dialog = dialog.body(error);
            }
            return dialog.into();
        };

        dialog = dialog.body(profile.name.as_str());

        let problem = self.validate(profile).err();

        let assignment = widget::list_column()
            .add(
                settings::item::builder(fl!("ip-settings", "automatic")).radio(
                    Assignment::Automatic,
                    Some(self.form.assignment),
                    Message::Assignment,
                ),
            )
            .add(settings::item::builder(fl!("ip-settings", "manual")).radio(
                Assignment::Manual,
                Some(self.form.assignment),
                Message::Assignment,
            ));

        let mut control = widget::column::with_capacity(4)
            .spacing(spacing.space_s)
            .push(assignment);

        if self.form.assignment == Assignment::Manual {
            for family in [Family::V4, Family::V6] {
                control = control.push(self.family_view(family));
            }
        }

        // The message sits under the scrolled fields, not inside them: at the end of the
        // scrolled column it would be out of sight below the IPv6 block.
        let mut body = widget::column::with_capacity(2)
            .spacing(spacing.space_s)
            .push(
                widget::scrollable(control)
                    .apply(widget::container)
                    .max_height(420.0),
            );

        let message = match problem {
            Some(Problem::Missing) | None => self.error.clone(),
            Some(problem) => Some(problem_text(problem)),
        };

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

        let save = widget::button::suggested(fl!("save"))
            .on_press_maybe((problem.is_none() && !self.saving).then_some(Message::Save));

        dialog.control(body).primary_action(save).into()
    }

    fn family_view(&self, family: Family) -> Element<'_, Message> {
        let form = self.form.family(family);

        let mut list = widget::list_column().add(
            settings::item::builder(family.label()).toggler(form.enabled, move |enabled| {
                Message::Enable(family, enabled)
            }),
        );

        if !form.enabled {
            return list.into();
        }

        let (prefix_label, prefix_placeholder) = match family {
            Family::V4 => (fl!("ip-settings", "mask"), "255.255.255.0"),
            Family::V6 => (fl!("ip-settings", "prefix"), "64"),
        };

        let fields = [
            (Field::Address, fl!("ip-settings", "address"), ""),
            (Field::Prefix, prefix_label, prefix_placeholder),
            (Field::Gateway, fl!("ip-settings", "gateway"), ""),
            (Field::Dns1, fl!("ip-settings", "dns-preferred"), ""),
            (Field::Dns2, fl!("ip-settings", "dns-alternate"), ""),
        ];

        for (field, label, placeholder) in fields {
            let input = widget::text_input(placeholder, form.field(field))
                .on_input(move |value| Message::Input(family, field, value))
                .width(Length::Fixed(220.0));

            list = list.add(settings::item(label, input));
        }

        list.into()
    }
}

impl Profile {
    fn from_saved(uuid: Arc<str>, saved: &nmrs::SavedConnection) -> Self {
        let (v4, extra4) = family_form(Family::V4, saved.ipv4.as_ref());
        let (v6, extra6) = family_form(Family::V6, saved.ipv6.as_ref());

        let assignment = if v4.enabled || v6.enabled {
            Assignment::Manual
        } else {
            Assignment::Automatic
        };

        Self {
            uuid,
            path: saved.path.clone(),
            name: saved.id.clone(),
            form: Form { assignment, v4, v6 },
            extra: [extra4, extra6],
        }
    }
}

/// The form of one family. Only a manual family shows its values; any other method shows the
/// family turned off, and a save leaves it as it was unless the user turns it on.
fn family_form<A: Copy + Into<IpAddr>>(
    family: Family,
    ip: Option<&IpSettings<A>>,
) -> (FamilyForm, Extra) {
    let Some(ip) = ip.filter(|ip| ip.method == IpMethod::Manual) else {
        return Default::default();
    };

    let mut addresses = ip
        .addresses
        .iter()
        .map(|address| (address.address.into(), address.prefix));
    let first = addresses.next();
    let mut dns = ip.dns.iter().map(|server| (*server).into());
    let text = |address: Option<IpAddr>| address.map(|a| a.to_string()).unwrap_or_default();

    let form = FamilyForm {
        enabled: true,
        address: text(first.map(|(address, _)| address)),
        prefix: first
            .map(|(_, prefix)| prefix_text(family, prefix))
            .unwrap_or_default(),
        gateway: text(ip.gateway.map(Into::into)),
        dns1: text(dns.next()),
        dns2: text(dns.next()),
    };

    let extra = Extra {
        addresses: addresses.collect(),
        dns: dns.collect(),
    };

    (form, extra)
}

/// IPv4 shows a dotted subnet mask, IPv6 a prefix length.
fn prefix_text(family: Family, prefix: u8) -> String {
    match family {
        Family::V4 => {
            let bits = u32::MAX
                .checked_shl(32 - u32::from(prefix.min(32)))
                .unwrap_or(0);
            Ipv4Addr::from(bits).to_string()
        }
        Family::V6 => prefix.to_string(),
    }
}

fn parse_address(family: Family, text: &str) -> Option<IpAddr> {
    let text = text.trim();
    match family {
        Family::V4 => text
            .parse::<Ipv4Addr>()
            .ok()
            .filter(|a| !a.is_unspecified())
            .map(IpAddr::V4),
        Family::V6 => text
            .parse::<Ipv6Addr>()
            .ok()
            .filter(|a| !a.is_unspecified())
            .map(IpAddr::V6),
    }
}

/// Accepts a prefix length (`24`, `/24`) for both families and a dotted mask
/// (`255.255.255.0`) for IPv4.
fn parse_prefix(family: Family, text: &str) -> Option<u8> {
    let text = text.trim();
    let text = text.strip_prefix('/').unwrap_or(text);

    if family == Family::V4 && text.contains('.') {
        let bits = u32::from(text.parse::<Ipv4Addr>().ok()?);
        let ones = bits.leading_ones();
        // A mask is contiguous: nothing may be set after the leading ones.
        let rest = bits.checked_shl(ones).unwrap_or(0);
        return u8::try_from(ones).ok().filter(|_| ones > 0 && rest == 0);
    }

    text.parse::<u8>()
        .ok()
        .filter(|prefix| (1..=family.max_prefix()).contains(prefix))
}

fn plan(family: Family, now: &Form, before: &Form, extra: &Extra) -> Result<Plan, Problem> {
    let manual_now = now.is_manual(family);
    let manual_before = before.is_manual(family);

    if !manual_now {
        return Ok(if manual_before {
            Plan::Automatic
        } else {
            Plan::Keep
        });
    }

    let form = now.family(family);
    if manual_before && form == before.family(family) {
        return Ok(Plan::Keep);
    }

    let optional = |text: &str, problem: Problem| -> Result<Option<IpAddr>, Problem> {
        if text.trim().is_empty() {
            Ok(None)
        } else {
            parse_address(family, text).map(Some).ok_or(problem)
        }
    };

    if form.address.trim().is_empty() || form.prefix.trim().is_empty() {
        return Err(Problem::Missing);
    }

    let address = parse_address(family, &form.address).ok_or(Problem::Address(family))?;
    let prefix = parse_prefix(family, &form.prefix).ok_or(Problem::Prefix(family))?;
    let gateway = optional(&form.gateway, Problem::Gateway(family))?;
    let dns1 = optional(&form.dns1, Problem::Dns(family))?;
    let dns2 = optional(&form.dns2, Problem::Dns(family))?;

    let mut addresses = vec![(address, prefix)];
    addresses.extend(extra.addresses.iter().copied());

    let mut dns: Vec<IpAddr> = dns1.into_iter().chain(dns2).collect();
    dns.extend(extra.dns.iter().copied());

    Ok(Plan::Manual {
        addresses,
        gateway,
        dns,
    })
}

fn problem_text(problem: Problem) -> String {
    match problem {
        Problem::Missing => String::new(),
        Problem::NoFamily => fl!("ip-settings-error", "no-family"),
        Problem::Address(family) => {
            fl!("ip-settings-error", "address", family = family.label())
        }
        Problem::Prefix(family) => {
            fl!("ip-settings-error", "prefix", family = family.label())
        }
        Problem::Gateway(family) => {
            fl!("ip-settings-error", "gateway", family = family.label())
        }
        Problem::Dns(family) => fl!("ip-settings-error", "dns", family = family.label()),
    }
}

fn owned(value: Value<'_>) -> Result<OwnedValue, String> {
    OwnedValue::try_from(value).map_err(|why| why.to_string())
}

/// Rewrites the keys the dialog owns in one `ipv4` / `ipv6` section.
///
/// The legacy `addresses` and `dns` keys are always dropped: when a client sends `addresses`,
/// NetworkManager ignores `address-data` and `gateway`. Name servers are written in the legacy
/// `dns` form, which every daemon version reads.
fn apply_plan(
    section: &mut HashMap<String, OwnedValue>,
    family: Family,
    plan: &Plan,
) -> Result<(), String> {
    let (addresses, gateway, dns) = match plan {
        Plan::Keep => return Ok(()),
        Plan::Automatic => {
            for key in OWNED_KEYS {
                section.remove(key);
            }
            section.remove("ignore-auto-dns");
            section.insert("method".into(), owned(Value::from("auto"))?);
            return Ok(());
        }
        Plan::Manual {
            addresses,
            gateway,
            dns,
        } => (addresses, gateway, dns),
    };

    for key in OWNED_KEYS {
        section.remove(key);
    }

    section.insert("method".into(), owned(Value::from("manual"))?);

    let address_data: Vec<HashMap<String, Value<'static>>> = addresses
        .iter()
        .map(|(address, prefix)| {
            HashMap::from([
                ("address".to_string(), Value::from(address.to_string())),
                ("prefix".to_string(), Value::from(u32::from(*prefix))),
            ])
        })
        .collect();
    section.insert("address-data".into(), owned(Value::from(address_data))?);

    if let Some(gateway) = gateway {
        section.insert("gateway".into(), owned(Value::from(gateway.to_string()))?);
    }

    if !dns.is_empty() {
        let value = match family {
            // `au`: each u32 holds the address octets in network order, so its in-memory bytes
            // are the octets, whatever the host byte order.
            Family::V4 => Value::from(
                dns.iter()
                    .filter_map(|server| match server {
                        IpAddr::V4(v4) => Some(u32::from_ne_bytes(v4.octets())),
                        IpAddr::V6(_) => None,
                    })
                    .collect::<Vec<u32>>(),
            ),
            Family::V6 => Value::from(
                dns.iter()
                    .filter_map(|server| match server {
                        IpAddr::V6(v6) => Some(v6.octets().to_vec()),
                        IpAddr::V4(_) => None,
                    })
                    .collect::<Vec<Vec<u8>>>(),
            ),
        };
        section.insert("dns".into(), owned(value)?);
    }

    Ok(())
}

async fn save(nm: &NetworkManager, profile: &Profile, plans: &[Plan; 2]) -> Result<(), SaveError> {
    let mut settings: Settings = nm
        .get_saved_connection_raw(&profile.uuid)
        .await
        .map_err(|why| SaveError::Update(why.to_string()))?;

    for (family, plan) in [Family::V4, Family::V6].into_iter().zip(plans) {
        if *plan == Plan::Keep {
            continue;
        }
        let section = settings.entry(family.section().to_string()).or_default();
        apply_plan(section, family, plan).map_err(SaveError::Update)?;
    }

    // GetSettings carries no secrets, and an Update without secrets keeps the stored ones.
    let connection = zbus::Proxy::new(
        nm.dbus_connection(),
        NM_DEST,
        profile.path.clone(),
        NM_SETTINGS_CONNECTION,
    )
    .await
    .map_err(|why| SaveError::Update(why.to_string()))?;

    connection
        .call_method("Update", &(settings,))
        .await
        .map_err(|why| SaveError::Update(why.to_string()))?;

    apply(nm, profile)
        .await
        .map_err(|why| SaveError::Apply(why.to_string()))
}

/// Puts the saved settings on every device the profile is active on: `Reapply` keeps the link
/// up; when the device refuses it, the profile is activated again.
async fn apply(nm: &NetworkManager, profile: &Profile) -> zbus::Result<()> {
    let dbus = nm.dbus_connection();
    let manager = zbus::Proxy::new(dbus, NM_DEST, NM_PATH, NM_IFACE).await?;
    let active: Vec<OwnedObjectPath> = manager.get_property("ActiveConnections").await?;

    for path in active {
        let connection = zbus::Proxy::new(dbus, NM_DEST, path, NM_ACTIVE_CONNECTION).await?;
        let uuid: String = connection.get_property("Uuid").await?;
        if uuid != profile.uuid.as_ref() {
            continue;
        }

        let devices: Vec<OwnedObjectPath> = connection.get_property("Devices").await?;
        for device_path in devices {
            let device = zbus::Proxy::new(dbus, NM_DEST, device_path.clone(), NM_DEVICE).await?;
            // An empty settings map reapplies the profile as it is saved now.
            let reapplied = device
                .call_method("Reapply", &(Settings::new(), 0u64, 0u32))
                .await;

            if let Err(why) = reapplied {
                tracing::warn!(?why, "reapply refused, activating the profile again");
                let root = OwnedObjectPath::try_from("/").map_err(zbus::Error::from)?;
                manager
                    .call_method(
                        "ActivateConnection",
                        &(profile.path.clone(), device_path, root),
                    )
                    .await?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manual(address: &str, prefix: &str) -> FamilyForm {
        FamilyForm {
            enabled: true,
            address: address.into(),
            prefix: prefix.into(),
            ..FamilyForm::default()
        }
    }

    fn automatic() -> Form {
        Form {
            assignment: Assignment::Automatic,
            v4: FamilyForm::default(),
            v6: FamilyForm::default(),
        }
    }

    #[test]
    fn prefix_accepts_mask_and_length() {
        assert_eq!(parse_prefix(Family::V4, "255.255.255.0"), Some(24));
        assert_eq!(parse_prefix(Family::V4, "255.255.255.255"), Some(32));
        assert_eq!(parse_prefix(Family::V4, "24"), Some(24));
        assert_eq!(parse_prefix(Family::V4, " /16 "), Some(16));
        assert_eq!(parse_prefix(Family::V6, "64"), Some(64));
    }

    #[test]
    fn prefix_rejects_holes_and_ranges() {
        assert_eq!(parse_prefix(Family::V4, "255.0.255.0"), None);
        assert_eq!(parse_prefix(Family::V4, "0.0.0.0"), None);
        assert_eq!(parse_prefix(Family::V4, "33"), None);
        assert_eq!(parse_prefix(Family::V4, "0"), None);
        assert_eq!(parse_prefix(Family::V6, "129"), None);
        assert_eq!(parse_prefix(Family::V6, "ffff::"), None);
    }

    #[test]
    fn mask_text_round_trips() {
        for prefix in 1..=32 {
            let text = prefix_text(Family::V4, prefix);
            assert_eq!(parse_prefix(Family::V4, &text), Some(prefix), "{text}");
        }
        assert_eq!(prefix_text(Family::V4, 24), "255.255.255.0");
        assert_eq!(prefix_text(Family::V6, 64), "64");
    }

    #[test]
    fn untouched_families_are_kept() {
        let before = automatic();
        assert_eq!(
            plan(Family::V4, &before, &before, &Extra::default()),
            Ok(Plan::Keep)
        );

        let before = Form {
            assignment: Assignment::Manual,
            v4: manual("192.168.1.10", "255.255.255.0"),
            v6: FamilyForm::default(),
        };
        assert_eq!(
            plan(Family::V4, &before, &before, &Extra::default()),
            Ok(Plan::Keep)
        );
        assert_eq!(
            plan(Family::V6, &before, &before, &Extra::default()),
            Ok(Plan::Keep)
        );
    }

    #[test]
    fn manual_to_automatic() {
        let before = Form {
            assignment: Assignment::Manual,
            v4: manual("192.168.1.10", "24"),
            v6: FamilyForm::default(),
        };
        let mut now = before.clone();
        now.assignment = Assignment::Automatic;

        assert_eq!(
            plan(Family::V4, &now, &before, &Extra::default()),
            Ok(Plan::Automatic)
        );
        // IPv6 was not manual: whatever method it has stays.
        assert_eq!(
            plan(Family::V6, &now, &before, &Extra::default()),
            Ok(Plan::Keep)
        );
    }

    #[test]
    fn automatic_to_manual() {
        let before = automatic();
        let mut now = before.clone();
        now.assignment = Assignment::Manual;
        now.v4 = FamilyForm {
            gateway: "192.168.1.1".into(),
            dns1: "1.1.1.1".into(),
            dns2: " ".into(),
            ..manual("192.168.1.10", "255.255.255.0")
        };
        let extra = Extra {
            addresses: vec![("10.0.0.2".parse().unwrap(), 8)],
            dns: vec!["9.9.9.9".parse().unwrap()],
        };

        assert_eq!(
            plan(Family::V4, &now, &before, &extra),
            Ok(Plan::Manual {
                addresses: vec![
                    ("192.168.1.10".parse().unwrap(), 24),
                    ("10.0.0.2".parse().unwrap(), 8),
                ],
                gateway: Some("192.168.1.1".parse().unwrap()),
                dns: vec!["1.1.1.1".parse().unwrap(), "9.9.9.9".parse().unwrap()],
            })
        );
    }

    #[test]
    fn invalid_fields_are_reported() {
        let before = automatic();
        let mut now = before.clone();
        now.assignment = Assignment::Manual;

        now.v4 = manual("", "24");
        assert_eq!(
            plan(Family::V4, &now, &before, &Extra::default()),
            Err(Problem::Missing)
        );

        now.v4 = manual("192.168.1.300", "24");
        assert_eq!(
            plan(Family::V4, &now, &before, &Extra::default()),
            Err(Problem::Address(Family::V4))
        );

        now.v4 = manual("fe80::1", "24");
        assert_eq!(
            plan(Family::V4, &now, &before, &Extra::default()),
            Err(Problem::Address(Family::V4))
        );

        now.v4 = FamilyForm {
            gateway: "gw".into(),
            ..manual("192.168.1.10", "24")
        };
        assert_eq!(
            plan(Family::V4, &now, &before, &Extra::default()),
            Err(Problem::Gateway(Family::V4))
        );

        now.v6 = FamilyForm {
            dns2: "1.1.1.1".into(),
            ..manual("2001:db8::10", "64")
        };
        assert_eq!(
            plan(Family::V6, &now, &before, &Extra::default()),
            Err(Problem::Dns(Family::V6))
        );
    }

    #[test]
    fn manual_section_drops_legacy_keys() {
        let mut section = HashMap::from([
            ("method".to_string(), owned(Value::from("auto")).unwrap()),
            (
                "addresses".to_string(),
                owned(Value::from(vec![vec![1u32, 24, 0]])).unwrap(),
            ),
            (
                "dns-data".to_string(),
                owned(Value::from(vec!["8.8.8.8"])).unwrap(),
            ),
            ("may-fail".to_string(), owned(Value::from(false)).unwrap()),
        ]);

        let plan = Plan::Manual {
            addresses: vec![("192.168.1.10".parse().unwrap(), 24)],
            gateway: Some("192.168.1.1".parse().unwrap()),
            dns: vec!["1.1.1.1".parse().unwrap(), "8.8.4.4".parse().unwrap()],
        };
        apply_plan(&mut section, Family::V4, &plan).unwrap();

        assert_eq!(*section["method"], Value::from("manual"));
        assert_eq!(*section["gateway"], Value::from("192.168.1.1"));
        assert_eq!(
            *section["dns"],
            Value::from(vec![
                u32::from_ne_bytes([1, 1, 1, 1]),
                u32::from_ne_bytes([8, 8, 4, 4]),
            ])
        );
        assert!(!section.contains_key("addresses"));
        assert!(!section.contains_key("dns-data"));
        assert!(section.contains_key("address-data"));
        assert_eq!(*section["may-fail"], Value::from(false));
    }

    #[test]
    fn automatic_section_clears_static_values() {
        let mut section = HashMap::from([
            ("method".to_string(), owned(Value::from("manual")).unwrap()),
            (
                "gateway".to_string(),
                owned(Value::from("192.168.1.1")).unwrap(),
            ),
            (
                "ignore-auto-dns".to_string(),
                owned(Value::from(true)).unwrap(),
            ),
            (
                "dns-search".to_string(),
                owned(Value::from(vec!["lan"])).unwrap(),
            ),
        ]);

        apply_plan(&mut section, Family::V4, &Plan::Automatic).unwrap();

        assert_eq!(*section["method"], Value::from("auto"));
        assert!(!section.contains_key("gateway"));
        assert!(!section.contains_key("ignore-auto-dns"));
        assert!(section.contains_key("dns-search"));
    }
}
