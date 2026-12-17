// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: adding a Wi-Fi network that does not broadcast its name, without nm-connection-editor.

use cosmic::iced::Length;
use cosmic::widget::{self, icon, settings};
use cosmic::{Element, Task};
use nmrs::NetworkManager;
use nmrs::builders::WifiConnectionBuilder;
use nmrs::raw::zvariant::OwnedObjectPath;
use secure_string::SecureString;

use super::backend;

/// Longest SSID 802.11 allows, in bytes.
const SSID_MAX: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    Wpa2,
    Wpa3,
}

impl Security {
    const ALL: [Self; 3] = [Self::Open, Self::Wpa2, Self::Wpa3];
}

#[derive(Clone, Debug)]
pub enum Message {
    Name(String),
    Security(usize),
    Password(SecureString),
    TogglePassword,
    Connect,
    Done(Result<(), Failure>),
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A saved profile already carries this name.
    Exists,
    /// NetworkManager did not save the profile.
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Problem {
    Name,
    Password,
    PasswordWpa3,
}

#[derive(Debug)]
pub struct Editor {
    name: String,
    security: Security,
    choices: Vec<String>,
    password: SecureString,
    password_hidden: bool,
    busy: bool,
    error: Option<String>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            name: String::new(),
            security: Security::Wpa2,
            choices: vec![
                fl!("hidden-wifi", "open"),
                fl!("hidden-wifi", "wpa2"),
                fl!("hidden-wifi", "wpa3"),
            ],
            password: SecureString::from(String::new()),
            password_hidden: true,
            busy: false,
            error: None,
        }
    }
}

impl Editor {
    pub fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let checked = check(&self.name, self.security, self.password.unsecure());

        let mut list = widget::list_column()
            .add(settings::item(
                fl!("hidden-wifi", "name"),
                widget::text_input("", self.name.as_str())
                    .on_input(Message::Name)
                    .width(Length::Fixed(220.0)),
            ))
            .add(settings::item(
                fl!("hidden-wifi", "security"),
                widget::dropdown(
                    self.choices.as_slice(),
                    Security::ALL.iter().position(|s| *s == self.security),
                    Message::Security,
                ),
            ));

        if self.security != Security::Open {
            list = list.add(settings::item(
                fl!("hidden-wifi", "password"),
                widget::text_input::secure_input(
                    "",
                    self.password.unsecure(),
                    Some(Message::TogglePassword),
                    self.password_hidden,
                )
                .on_input(|input| Message::Password(SecureString::from(input)))
                .on_submit(|_| Message::Connect)
                .width(Length::Fixed(220.0)),
            ));
        }

        let mut control = widget::column::with_capacity(3)
            .spacing(spacing.space_s)
            .push(list);

        if self.security == Security::Open {
            control = control.push(widget::text::caption(fl!("hidden-wifi", "open-note")));
        }

        let message = match checked {
            Err(Some(problem)) => Some(problem_text(problem)),
            _ => self.error.clone(),
        };
        if let Some(message) = message {
            control = control.push(
                widget::text::body(message).class(cosmic::theme::Text::Color(
                    cosmic::theme::active()
                        .cosmic()
                        .destructive_text_color()
                        .into(),
                )),
            );
        }

        widget::dialog()
            .title(fl!("hidden-wifi"))
            .body(fl!("hidden-wifi", "body"))
            .icon(icon::from_name("network-wireless-symbolic").size(64))
            .control(control)
            .primary_action(
                widget::button::suggested(fl!("connect"))
                    .on_press_maybe((checked.is_ok() && !self.busy).then_some(Message::Connect)),
            )
            .secondary_action(widget::button::standard(fl!("cancel")).on_press(Message::Cancel))
            .into()
    }
}

/// Handles a dialog message. `editor` becomes `None` when the dialog closes. `device` is the
/// card the page shows; without one NetworkManager picks the card itself.
pub fn update(
    editor: &mut Option<Editor>,
    nm: Option<&NetworkManager>,
    device: Option<OwnedObjectPath>,
    message: Message,
) -> Task<Message> {
    let Some(form) = editor.as_mut() else {
        return Task::none();
    };

    match message {
        // A failure belongs to the attempt; any edit makes it stale.
        Message::Name(name) => {
            form.name = name;
            form.error = None;
        }
        Message::Security(index) => {
            if let Some(security) = Security::ALL.get(index) {
                form.security = *security;
                form.error = None;
            }
        }
        Message::Password(password) => {
            form.password = password;
            form.error = None;
        }
        Message::TogglePassword => form.password_hidden = !form.password_hidden,

        Message::Connect => {
            let (Some(nm), false) = (nm.cloned(), form.busy) else {
                return Task::none();
            };
            if check(&form.name, form.security, form.password.unsecure()).is_err() {
                return Task::none();
            }

            form.busy = true;
            form.error = None;
            let ssid = form.name.clone();
            let security = form.security;
            let password = form.password.clone();

            return cosmic::task::future(async move {
                Message::Done(add(&nm, &ssid, security, &password, device).await)
            });
        }

        Message::Done(Ok(())) | Message::Cancel => *editor = None,

        Message::Done(Err(failure)) => {
            form.busy = false;
            form.error = Some(match failure {
                Failure::Exists => fl!("hidden-wifi-error", "exists"),
                Failure::Add => fl!("hidden-wifi-error", "add"),
            });
        }
    }

    Task::none()
}

/// Saves the profile and starts connecting. A network out of range stays saved and comes up by
/// itself when it is near; a wrong password brings the page's own password dialog.
async fn add(
    nm: &NetworkManager,
    ssid: &str,
    security: Security,
    password: &SecureString,
    device: Option<OwnedObjectPath>,
) -> Result<(), Failure> {
    match nm.has_saved_connection(ssid).await {
        Ok(true) => return Err(Failure::Exists),
        Ok(false) => (),
        Err(why) => tracing::warn!(%why, "failed to look up saved networks"),
    }

    let builder = WifiConnectionBuilder::new(ssid)
        .hidden(true)
        .autoconnect(true)
        .ipv4_auto()
        .ipv6_auto();
    let builder = match security {
        Security::Open => builder.open(),
        Security::Wpa2 => builder.wpa_psk(password.unsecure()),
        Security::Wpa3 => builder.sae(password.unsecure()),
    };

    let path = nm.add_connection(builder.build()).await.map_err(|why| {
        tracing::error!(%why, "failed to save the hidden network");
        Failure::Add
    })?;

    if let Err(why) = backend::activate(nm, path, device).await {
        tracing::warn!(%why, "failed to start connecting to the hidden network");
    }

    Ok(())
}

/// Whether the form can be sent; `Err(None)` while a required field is empty.
fn check(name: &str, security: Security, password: &str) -> Result<(), Option<Problem>> {
    if name.is_empty() {
        return Err(None);
    }
    if name.len() > SSID_MAX {
        return Err(Some(Problem::Name));
    }

    match security {
        Security::Open => Ok(()),
        _ if password.is_empty() => Err(None),
        // A WPA2 passphrase is 8-63 bytes, or the 256-bit key itself as 64 hex digits.
        Security::Wpa2 => {
            let raw_key = password.len() == 64 && password.bytes().all(|b| b.is_ascii_hexdigit());
            if raw_key || (8..=63).contains(&password.len()) {
                Ok(())
            } else {
                Err(Some(Problem::Password))
            }
        }
        // SAE takes a password of any length; 8 is the floor WPA3 networks share with WPA2.
        Security::Wpa3 => {
            if password.len() >= 8 {
                Ok(())
            } else {
                Err(Some(Problem::PasswordWpa3))
            }
        }
    }
}

fn problem_text(problem: Problem) -> String {
    match problem {
        Problem::Name => fl!("hidden-wifi-error", "name"),
        Problem::Password => fl!("hidden-wifi-error", "password"),
        Problem::PasswordWpa3 => fl!("hidden-wifi-error", "password-wpa3"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(check("", Security::Open, ""), Err(None));
        assert_eq!(check("Офіс", Security::Open, ""), Ok(()));
        assert_eq!(check(&"a".repeat(32), Security::Open, ""), Ok(()));
        assert_eq!(
            check(&"a".repeat(33), Security::Open, ""),
            Err(Some(Problem::Name))
        );
        // 17 Cyrillic letters are 34 bytes.
        assert_eq!(
            check(&"ж".repeat(17), Security::Open, ""),
            Err(Some(Problem::Name))
        );
    }

    #[test]
    fn wpa2_passwords() {
        assert_eq!(check("net", Security::Wpa2, ""), Err(None));
        assert_eq!(
            check("net", Security::Wpa2, "1234567"),
            Err(Some(Problem::Password))
        );
        assert_eq!(check("net", Security::Wpa2, "12345678"), Ok(()));
        assert_eq!(check("net", Security::Wpa2, &"a".repeat(63)), Ok(()));
        assert_eq!(check("net", Security::Wpa2, &"f".repeat(64)), Ok(()));
        assert_eq!(
            check("net", Security::Wpa2, &"z".repeat(64)),
            Err(Some(Problem::Password))
        );
    }

    #[test]
    fn wpa3_passwords() {
        assert_eq!(
            check("net", Security::Wpa3, "short"),
            Err(Some(Problem::PasswordWpa3))
        );
        assert_eq!(check("net", Security::Wpa3, &"a".repeat(100)), Ok(()));
    }

    #[test]
    fn open_networks_ignore_the_password() {
        assert_eq!(check("net", Security::Open, "x"), Ok(()));
    }
}
