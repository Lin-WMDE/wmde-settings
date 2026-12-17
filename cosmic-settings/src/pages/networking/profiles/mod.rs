// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: network profiles - sets of wired connections, bridges and VLANs with a VPN that stays
//! on, switched by hand.

mod nm;
pub mod store;

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, settings};
use cosmic::{Apply, Element, Task};
use cosmic_settings_page::{self as page, Section, section};
use futures::{FutureExt, SinkExt, StreamExt};
use slotmap::SlotMap;

use super::backend as network_manager;
use store::{Profile, Profiles};

/// How long the page waits for a burst of NetworkManager events to settle before it reads the
/// state again: a switch fires dozens of them.
const SETTLE: Duration = Duration::from_millis(200);

#[derive(Clone, Debug)]
pub enum Message {
    NetworkManagerConnect(nmrs::NetworkManager),
    Loaded(Arc<nm::Snapshot>),
    Error(String),
    /// Opens the dialog of a new profile.
    Add,
    /// Opens the dialog of a profile by its id.
    Edit(String),
    Name(String),
    Vpn(usize),
    VpnOnly(bool),
    Save,
    /// Turns the profile on.
    Switch(String),
    Delete(String),
    Confirm,
    /// The NetworkManager side is done; the profiles to keep.
    Done(Result<Profiles, String>),
    Menu(Option<String>),
    CancelDialog,
}

impl From<Message> for crate::app::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::NetworkProfiles(message).into()
    }
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::NetworkProfiles(message)
    }
}

#[derive(Debug)]
enum Dialog {
    Profile(Form),
    Confirm {
        id: String,
        title: String,
        body: String,
    },
}

#[derive(Debug)]
struct Form {
    /// `None` for a new profile.
    id: Option<String>,
    name: String,
    /// The VPN choices after "no VPN".
    vpns: Vec<Arc<nm::Conn>>,
    choices: Vec<String>,
    vpn: usize,
    vpn_only: bool,
}

impl Form {
    fn vpn(&self) -> Option<&nm::Conn> {
        self.vpn
            .checked_sub(1)
            .and_then(|index| self.vpns.get(index))
            .map(|conn| &**conn)
    }

    /// Why the profile cannot be saved yet; `Err(None)` while the name is empty.
    fn problem(&self, profiles: &Profiles) -> Result<(), Option<String>> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(None);
        }
        if profiles
            .list
            .iter()
            .any(|profile| profile.name == name && Some(&profile.id) != self.id.as_ref())
        {
            return Err(Some(fl!("network-profiles-error", "name-taken")));
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct Page {
    entity: page::Entity,
    nm: Option<nmrs::NetworkManager>,
    nm_task: Option<tokio::sync::oneshot::Sender<()>>,
    snapshot: Option<Arc<nm::Snapshot>>,
    profiles: Profiles,
    dialog: Option<Dialog>,
    busy: bool,
    /// The last failure, shown in the open dialog or else above the list.
    error: Option<String>,
    /// The profile whose menu is open.
    menu: Option<String>,
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn info(&self) -> page::Info {
        page::Info::new("network-profiles", "network-workgroup-symbolic")
            .title(fl!("network-profiles"))
            .description(fl!("network-profiles", "desc"))
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![sections.insert(profiles_section())])
    }

    fn header_view(&self) -> Option<Element<'_, crate::pages::Message>> {
        widget::button::standard(fl!("network-profiles", "add"))
            .on_press_maybe((self.snapshot.is_some() && !self.busy).then_some(Message::Add))
            .apply(widget::container)
            .width(Length::Fill)
            .align_x(Alignment::End)
            .apply(Element::from)
            .map(crate::pages::Message::NetworkProfiles)
            .apply(Some)
    }

    // WMDE: Escape and closing the dialog window cancel the dialog, as its cancel button does.
    fn dialog_cancel(&self) -> Option<crate::pages::Message> {
        self.dialog
            .as_ref()
            .map(|_| crate::pages::Message::NetworkProfiles(Message::CancelDialog))
    }

    fn dialog(&self) -> Option<Element<'_, crate::pages::Message>> {
        let view = match self.dialog.as_ref()? {
            Dialog::Profile(form) => self.profile_dialog(form),
            Dialog::Confirm { title, body, .. } => {
                let mut dialog = widget::dialog()
                    .title(title.as_str())
                    .body(body.as_str())
                    .primary_action(
                        widget::button::destructive(fl!("remove"))
                            .on_press_maybe((!self.busy).then_some(Message::Confirm)),
                    )
                    .secondary_action(
                        widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
                    );
                if let Some(error) = self.error.as_deref() {
                    dialog = dialog.control(error_text(error));
                }
                dialog.into()
            }
        };

        Some(view.map(crate::pages::Message::NetworkProfiles))
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        self.profiles = store::load();
        if self.nm_task.is_some() {
            return Task::none();
        }

        cosmic::task::future(async move {
            nmrs::NetworkManager::new()
                .await
                .context("failed to connect to NetworkManager")
                .map_or_else(
                    |why| Message::Error(why.to_string()),
                    Message::NetworkManagerConnect,
                )
                .apply(crate::pages::Message::NetworkProfiles)
        })
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        if let Some(cancel) = self.nm_task.take() {
            _ = cancel.send(());
        }

        self.nm = None;
        self.snapshot = None;
        self.dialog = None;
        self.menu = None;
        self.error = None;
        self.busy = false;

        Task::none()
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        match message {
            Message::NetworkManagerConnect(nm) => return self.connect(nm),

            Message::Loaded(snapshot) => self.snapshot = Some(snapshot),

            Message::Error(why) => tracing::error!(why, "network profiles"),

            Message::Add => self.open_form(None),

            Message::Edit(id) => {
                self.menu = None;
                self.open_form(Some(id));
            }

            Message::Name(name) => {
                if let Some(Dialog::Profile(form)) = self.dialog.as_mut() {
                    form.name = name;
                }
            }

            Message::Vpn(index) => {
                if let Some(Dialog::Profile(form)) = self.dialog.as_mut() {
                    form.vpn = index;
                }
            }

            Message::VpnOnly(on) => {
                if let Some(Dialog::Profile(form)) = self.dialog.as_mut() {
                    form.vpn_only = on;
                }
            }

            Message::Save => return self.save(),

            Message::Switch(id) => {
                self.menu = None;
                if self.busy || self.profiles.get(&id).is_none() {
                    return Task::none();
                }
                let before = self.profiles.clone();
                let mut after = before.clone();
                after.active = Some(id.clone());
                let guard = guard_name();
                return self.run(move |nm| async move {
                    apply(&nm, &before, &after, &id, &guard).await?;
                    Ok(after)
                });
            }

            Message::Delete(id) => {
                self.menu = None;
                let Some(profile) = self.profiles.get(&id) else {
                    return Task::none();
                };
                let last = self.profiles.list.len() == 1;
                let connections: Vec<&str> = self
                    .snapshot
                    .as_ref()
                    .map(|snapshot| {
                        snapshot
                            .of_profile(&id)
                            .map(|conn| conn.id.as_str())
                            .collect()
                    })
                    .unwrap_or_default();

                let body = if last {
                    fl!("network-profiles-delete", "last")
                } else if connections.is_empty() {
                    fl!("network-profiles-delete", "none")
                } else {
                    fl!(
                        "network-profiles-delete",
                        "connections",
                        connections = connections.join(", ")
                    )
                };

                self.error = None;
                self.dialog = Some(Dialog::Confirm {
                    title: fl!("network-profiles-delete", name = profile.name.as_str()),
                    body,
                    id,
                });
            }

            Message::Confirm => {
                let Some(Dialog::Confirm { id, .. }) = self.dialog.as_ref() else {
                    return Task::none();
                };
                let id = id.clone();
                let before = self.profiles.clone();
                let mut after = before.clone();
                after.list.retain(|profile| profile.id != id);
                if after.active.as_deref() == Some(&id) {
                    after.active = None;
                }

                return self.run(move |nm| async move {
                    let snapshot = nm::snapshot(&nm).await?;
                    if after.list.is_empty() {
                        // The last profile leaves its connections to everyone.
                        let managed = nm::managed_vpns(&before, &after);
                        nm::write(&nm, nm::changes(&snapshot, &managed, None, None, false)).await?;
                        nm::write(&nm, nm::release(&snapshot)).await?;
                        nm::sync_guard(&nm, &snapshot, None, "").await?;
                    } else {
                        nm::delete_connections(&nm, &snapshot, &id).await?;
                    }
                    Ok(after)
                });
            }

            Message::Done(Ok(profiles)) => {
                self.busy = false;
                match store::save(&profiles) {
                    Ok(()) => {
                        self.profiles = profiles;
                        self.dialog = None;
                        self.error = None;
                    }
                    Err(why) => {
                        tracing::error!(why, "failed to save the network profiles");
                        self.error = Some(fl!("network-profiles-error", "action"));
                    }
                }
            }

            Message::Done(Err(why)) => {
                tracing::error!(why, "network profile action failed");
                self.busy = false;
                self.error = Some(fl!("network-profiles-error", "action"));
            }

            Message::Menu(id) => self.menu = id,

            Message::CancelDialog => {
                if !self.busy {
                    self.dialog = None;
                    self.error = None;
                }
            }
        }

        Task::none()
    }

    fn open_form(&mut self, id: Option<String>) {
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        let profile = id.as_deref().and_then(|id| self.profiles.get(id));
        if id.is_some() && profile.is_none() {
            return;
        }

        let vpns: Vec<Arc<nm::Conn>> = snapshot.vpns().cloned().map(Arc::new).collect();
        let mut choices = vec![fl!("network-profiles", "no-vpn")];
        choices.extend(vpns.iter().map(|vpn| vpn.id.clone()));
        let vpn = profile
            .and_then(|profile| profile.vpn.as_deref())
            .and_then(|uuid| vpns.iter().position(|vpn| &*vpn.uuid == uuid))
            .map_or(0, |index| index + 1);
        let vpn_only = profile.is_some_and(|profile| profile.vpn_only);

        self.error = None;
        self.dialog = Some(Dialog::Profile(Form {
            name: profile
                .map(|profile| profile.name.clone())
                .unwrap_or_default(),
            id,
            vpns,
            choices,
            vpn,
            vpn_only,
        }));
    }

    fn save(&mut self) -> Task<crate::app::Message> {
        let Some(Dialog::Profile(form)) = self.dialog.as_ref() else {
            return Task::none();
        };
        let Some(snapshot) = self.snapshot.as_ref() else {
            return Task::none();
        };
        if self.busy || form.problem(&self.profiles).is_err() {
            return Task::none();
        }

        let name = form.name.trim().to_owned();
        let vpn = form.vpn().map(|vpn| vpn.uuid.to_string());
        let vpn_only = vpn.is_some() && form.vpn_only;
        let before = self.profiles.clone();
        let mut after = before.clone();
        let guard = guard_name();

        match form.id.clone() {
            // Editing: a new VPN of the profile that is on takes effect at once.
            Some(id) => {
                let Some(profile) = after.list.iter_mut().find(|profile| profile.id == id) else {
                    return Task::none();
                };
                let vpn_changed = profile.vpn != vpn || profile.vpn_only != vpn_only;
                profile.name = name;
                profile.vpn = vpn;
                profile.vpn_only = vpn_only;
                let reapply = vpn_changed && after.active.as_deref() == Some(id.as_str());

                self.run(move |nm| async move {
                    if reapply {
                        apply(&nm, &before, &after, &id, &guard).await?;
                    }
                    Ok(after)
                })
            }

            // The first profile takes the wired side as it is and is on at once.
            None if before.list.is_empty() => {
                let id = store::new_id();
                after.list.push(Profile {
                    id: id.clone(),
                    name,
                    vpn,
                    vpn_only,
                });
                after.active = Some(id.clone());

                self.run(move |nm| async move {
                    let snapshot = nm::snapshot(&nm).await?;
                    nm::write(&nm, nm::adoption(&snapshot, &id)).await?;
                    apply(&nm, &before, &after, &id, &guard).await?;
                    Ok(after)
                })
            }

            // A further profile gets a DHCP connection on each card and stays off.
            None => {
                let id = store::new_id();
                let cards = snapshot.cards.clone();
                after.list.push(Profile {
                    id: id.clone(),
                    name: name.clone(),
                    vpn,
                    vpn_only,
                });

                self.run(move |nm| async move {
                    nm::create_connections(&nm, &cards, &id, &name).await?;
                    Ok(after)
                })
            }
        }
    }

    /// Runs the NetworkManager side of an action and reports it with `Done`.
    fn run<F, Fut>(&mut self, action: F) -> Task<crate::app::Message>
    where
        F: FnOnce(nmrs::NetworkManager) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Profiles, network_manager::Error>> + Send + 'static,
    {
        let Some(nm) = self.nm.clone() else {
            return Task::none();
        };

        self.busy = true;
        self.error = None;
        cosmic::task::future(async move {
            Message::Done(action(nm).await.map_err(|why| why.to_string()))
        })
    }

    fn connect(&mut self, nm: nmrs::NetworkManager) -> Task<crate::app::Message> {
        if self.nm_task.is_some() {
            return Task::none();
        }

        self.nm = Some(nm.clone());

        let (canceller, task) = crate::utils::forward_event_loop(move |mut sender| async move {
            _ = sender
                .send(crate::pages::Message::NetworkProfiles(
                    load(nm.clone()).await,
                ))
                .await;

            let events = match nm.network_events().await {
                Ok(events) => events,
                Err(why) => {
                    tracing::error!(%why, "no NetworkManager events");
                    return futures::future::pending().await;
                }
            };
            futures::pin_mut!(events);

            while let Some(event) = events.next().await {
                match event {
                    Ok(
                        nmrs::NetworkEvent::DeviceChanged { .. }
                        | nmrs::NetworkEvent::ActiveConnectionsChanged
                        | nmrs::NetworkEvent::SettingsChanged(_)
                        | nmrs::NetworkEvent::NetworkManagerRestarted,
                    ) => {}
                    Ok(_) => continue,
                    Err(why) => {
                        tracing::warn!(%why, "NetworkManager event stream");
                        continue;
                    }
                }

                tokio::time::sleep(SETTLE).await;
                while let Some(Some(_)) = events.next().now_or_never() {}

                _ = sender
                    .send(crate::pages::Message::NetworkProfiles(
                        load(nm.clone()).await,
                    ))
                    .await;
            }
        });

        self.nm_task = Some(canceller);
        task.map(crate::app::Message::from)
    }

    fn profile_dialog<'a>(&'a self, form: &'a Form) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let problem = form.problem(&self.profiles).err().flatten();
        let ready = form.problem(&self.profiles).is_ok();

        let list = widget::list_column()
            .add(settings::item(
                fl!("network-profiles", "name"),
                widget::text_input("", form.name.as_str())
                    .on_input(Message::Name)
                    .width(Length::Fixed(220.0)),
            ))
            .add(settings::item(
                fl!("network-profiles", "vpn"),
                widget::dropdown(form.choices.as_slice(), Some(form.vpn), Message::Vpn),
            ));

        let mut control = widget::column::with_capacity(5)
            .spacing(spacing.space_s)
            .push(list);

        if let Some(vpn) = form.vpn() {
            let note = match vpn.kind {
                nm::Kind::WireGuard => fl!("network-profiles", "wireguard-note"),
                _ => fl!("network-profiles", "vpn-note"),
            };
            control = control.push(widget::text::caption(note));
            if vpn.needs_user {
                control = control.push(error_text(&fl!("network-profiles", "vpn-needs-user")));
            }

            control = control.push(widget::list_column().add(settings::item(
                fl!("network-profiles", "vpn-only"),
                widget::toggler(form.vpn_only).on_toggle(Message::VpnOnly),
            )));
            if form.vpn_only {
                control = control.push(widget::text::caption(fl!(
                    "network-profiles",
                    "vpn-only-note"
                )));
                if vpn.kind == nm::Kind::Vpn {
                    control = control.push(widget::text::caption(fl!(
                        "network-profiles",
                        "vpn-only-plugin"
                    )));
                }
            }
        }

        if form.id.is_none() {
            control = control.push(widget::text::caption(if self.profiles.list.is_empty() {
                fl!("network-profiles", "first-note")
            } else {
                fl!("network-profiles", "next-note")
            }));
        }

        if let Some(message) = problem.as_ref().or(self.error.as_ref()) {
            control = control.push(error_text(message));
        }

        let (title, button) = if form.id.is_some() {
            (fl!("network-profiles", "edit"), fl!("save"))
        } else {
            (
                fl!("network-profiles", "add"),
                fl!("network-profiles", "create"),
            )
        };

        widget::dialog()
            .title(title)
            .control(control)
            .primary_action(
                widget::button::suggested(button)
                    .on_press_maybe((ready && !self.busy).then_some(Message::Save)),
            )
            .secondary_action(
                widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
            )
            .into()
    }

    fn row_controls<'a>(&'a self, texts: &RowTexts<'a>, profile: &Profile) -> Element<'a, Message> {
        let active = self.profiles.active.as_deref() == Some(profile.id.as_str());
        let state: Element<'_, Message> = if active {
            widget::text::body(texts.active)
                .align_y(Alignment::Center)
                .into()
        } else {
            widget::button::text(texts.switch)
                .on_press_maybe((!self.busy).then(|| Message::Switch(profile.id.clone())))
                .into()
        };

        let more = widget::button::icon(widget::icon::from_name("view-more-symbolic"));
        let more: Element<'_, Message> = if self.menu.as_ref() == Some(&profile.id) {
            // The profile that is on goes only as the last one: another one takes over first.
            let removable = !active || self.profiles.list.len() == 1;
            widget::column::with_capacity(2)
                .push(menu_button(Message::Edit(profile.id.clone()), texts.edit))
                .push_maybe(
                    removable
                        .then(|| menu_button(Message::Delete(profile.id.clone()), texts.remove)),
                )
                .width(Length::Fixed(200.0))
                .apply(widget::container)
                .padding(cosmic::theme::spacing().space_xxs)
                .class(cosmic::theme::Container::Dropdown)
                .apply(|popup| {
                    widget::popover(more.on_press(Message::Menu(None)))
                        .position(widget::popover::Position::Bottom)
                        .on_close(Message::Menu(None))
                        .popup(popup)
                })
                .into()
        } else {
            widget::tooltip(
                more.on_press_maybe((!self.busy).then(|| Message::Menu(Some(profile.id.clone())))),
                widget::text::body(texts.more),
                widget::tooltip::Position::Top,
            )
            .into()
        };

        widget::row::with_capacity(2)
            .push(state)
            .push(more)
            .align_y(Alignment::Center)
            .spacing(cosmic::theme::spacing().space_xxs)
            .into()
    }
}

/// Labels every row shares, prepared with the section.
struct RowTexts<'a> {
    active: &'a str,
    switch: &'a str,
    edit: &'a str,
    remove: &'a str,
    more: &'a str,
}

/// The name of the guard connection, as other network tools list it.
fn guard_name() -> String {
    fl!("network-profiles", "vpn-only")
}

/// Switches the network onto `target` with the profiles as `after` has them.
///
/// The guard goes up before the VPN moves into its table and comes down after the VPN left it,
/// so traffic never goes around a VPN that is meant to carry it.
async fn apply(
    nm: &nmrs::NetworkManager,
    before: &Profiles,
    after: &Profiles,
    target: &str,
    guard_name: &str,
) -> Result<(), network_manager::Error> {
    let snapshot = nm::snapshot(nm).await?;
    let managed = nm::managed_vpns(before, after);
    let profile = after.get(target);
    let vpn = profile.and_then(|profile| profile.vpn.as_deref());
    let vpn_only = vpn.is_some() && profile.is_some_and(|profile| profile.vpn_only);

    // A VPN that is gone leaves only the local network.
    let guard = if vpn_only {
        let vpn = vpn.and_then(|uuid| snapshot.get(uuid));
        let wireguard = vpn.is_some_and(|vpn| vpn.kind == nm::Kind::WireGuard);
        let servers = match vpn {
            Some(vpn) => nm::resolve(&vpn.servers).await,
            None => Vec::new(),
        };
        let guard = nm::Guard::new(wireguard, &servers);
        nm::sync_guard(nm, &snapshot, Some(&guard), guard_name).await?;
        Some(guard)
    } else {
        None
    };

    let changes = nm::changes(&snapshot, &managed, Some(target), vpn, vpn_only);
    let restart_vpn = changes
        .iter()
        .any(|(uuid, change)| Some(&**uuid) == vpn && change.routing.is_some());
    nm::write(nm, changes).await?;
    nm::bring_up(nm, &snapshot, &managed, target, vpn, restart_vpn).await;

    if guard.is_none() {
        nm::sync_guard(nm, &snapshot, None, guard_name).await?;
    }
    Ok(())
}

fn profiles_section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        title = fl!("network-profiles");
        none = fl!("network-profiles", "none");
        note = fl!("network-profiles", "note");
        no_vpn = fl!("network-profiles", "no-vpn");
        vpn_missing = fl!("network-profiles", "vpn-missing");
        active = fl!("network-profiles", "active");
        switch = fl!("network-profiles", "switch");
        edit = fl!("network-profiles", "edit");
        remove = fl!("remove");
        more = fl!("more-options");
    });

    Section::default()
        .title(fl!("network-profiles"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let Some(snapshot) = page.snapshot.as_ref() else {
                return widget::space().into();
            };

            let mut list = settings::section().title(&*descriptions[title]);
            if page.profiles.list.is_empty() {
                list = list.add(settings::item_row(vec![
                    widget::text::body(&*descriptions[none]).into(),
                ]));
            }

            let texts = RowTexts {
                active: &descriptions[active],
                switch: &descriptions[switch],
                edit: &descriptions[edit],
                remove: &descriptions[remove],
                more: &descriptions[more],
            };

            for profile in &page.profiles.list {
                let vpn = match profile.vpn.as_deref() {
                    None => descriptions[no_vpn].to_string(),
                    Some(uuid) => snapshot.get(uuid).map_or_else(
                        || descriptions[vpn_missing].to_string(),
                        |vpn| {
                            if profile.vpn_only {
                                fl!("network-profiles", "with-vpn-only", vpn = vpn.id.as_str())
                            } else {
                                fl!("network-profiles", "with-vpn", vpn = vpn.id.as_str())
                            }
                        },
                    ),
                };

                list = list.add(
                    settings::item::builder(profile.name.as_str())
                        .description(vpn)
                        .control(page.row_controls(&texts, profile)),
                );
            }

            // An open dialog shows the failure itself.
            let page_error = page
                .dialog
                .is_none()
                .then_some(page.error.as_deref())
                .flatten();

            widget::column::with_capacity(3)
                .spacing(cosmic::theme::spacing().space_xs)
                .push_maybe(page_error.map(error_text))
                .push(list)
                .push(widget::text::caption(&*descriptions[note]))
                .apply(Element::from)
                .map(crate::pages::Message::NetworkProfiles)
        })
}

/// The `Loaded` message with the state as NetworkManager has it now.
async fn load(nm: nmrs::NetworkManager) -> Message {
    match nm::snapshot(&nm).await {
        Ok(snapshot) => Message::Loaded(Arc::new(snapshot)),
        Err(why) => Message::Error(why.to_string()),
    }
}

fn menu_button(message: Message, text: &str) -> Element<'_, Message> {
    let spacing = cosmic::theme::spacing();
    widget::text::body(text)
        .align_y(Alignment::Center)
        .apply(widget::button::custom)
        .padding([spacing.space_xxxs, spacing.space_xs])
        .width(Length::Fill)
        .class(cosmic::theme::Button::MenuItem)
        .on_press(message)
        .into()
}

fn error_text<'a, M: 'a>(message: &str) -> Element<'a, M> {
    widget::text::body(message.to_owned())
        .class(cosmic::theme::Text::Color(
            cosmic::theme::active()
                .cosmic()
                .destructive_text_color()
                .into(),
        ))
        .into()
}
