// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: bridges and VLANs, made and taken apart without nm-connection-editor.

mod acl;
mod nm;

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
use super::ip_settings;

/// How long the page waits for a burst of NetworkManager events to settle before it reads the
/// state again: making a bridge fires dozens of them.
const SETTLE: Duration = Duration::from_millis(200);

#[derive(Clone, Debug)]
pub enum Message {
    NetworkManagerConnect(nmrs::NetworkManager),
    Loaded(Arc<nm::Snapshot>),
    Error(String),
    NewBridge,
    NewVlan,
    Name(String),
    Port(usize),
    CopyIp(bool),
    /// The new-bridge dialog's "let virtual machines use it".
    AllowVms(bool),
    /// Let virtual machines use the named bridge, or stop letting them.
    Acl(String, bool),
    AclDone(Result<(), acl::Failure>),
    /// Read the state again: the ACL file raises no NetworkManager event.
    Reload,
    Parent(usize),
    Number(String),
    Create,
    /// A link was made; `Some` opens the IP settings of the new profile.
    Created(Result<Option<Arc<str>>, String>),
    Connect(Arc<str>),
    Disconnect(Arc<str>),
    Dismantle(Arc<str>),
    RemoveVlan(Arc<str>),
    Confirm,
    Done(Result<(), String>),
    IpSettings(Arc<str>),
    IpEditor(ip_settings::Message),
    Menu(Option<Arc<str>>),
    CancelDialog,
}

impl From<Message> for crate::app::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Bridges(message).into()
    }
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Bridges(message)
    }
}

#[derive(Debug)]
enum Dialog {
    Bridge(BridgeForm),
    Vlan(VlanForm),
    Confirm {
        action: Action,
        title: String,
        body: String,
        button: String,
    },
}

#[derive(Debug)]
struct BridgeForm {
    name: String,
    /// Free cards; the choice after the last one is a bridge without a port.
    cards: Vec<nm::Card>,
    choices: Vec<String>,
    port: usize,
    copy_ip: bool,
    /// Add the bridge to QEMU's ACL once it is made.
    allow_vms: bool,
}

#[derive(Debug)]
struct VlanForm {
    parents: Vec<String>,
    parent: usize,
    number: String,
    name: String,
    /// The user typed a name: it no longer follows the parent and the number.
    name_edited: bool,
}

#[derive(Clone, Debug)]
enum Action {
    /// The bridge, and its `allow` line to remove when it has one.
    Dismantle(Arc<str>, Option<String>),
    RemoveVlan(Arc<str>),
}

#[derive(Debug, Default)]
pub struct Page {
    entity: page::Entity,
    nm: Option<nmrs::NetworkManager>,
    nm_task: Option<tokio::sync::oneshot::Sender<()>>,
    snapshot: Option<Arc<nm::Snapshot>>,
    dialog: Option<Dialog>,
    busy: bool,
    /// The last failure, shown in the open dialog or else above the lists.
    error: Option<String>,
    ip_editor: Option<ip_settings::Editor>,
    /// The row whose menu is open.
    menu: Option<Arc<str>>,
    /// The `allow` line to remove once the bridge being dismantled is gone.
    pending_revoke: Option<String>,
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn info(&self) -> page::Info {
        page::Info::new("bridges-vlan", "network-wired-symbolic")
            .title(fl!("bridges-vlan"))
            .description(fl!("bridges-vlan", "desc"))
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![
            sections.insert(bridges_section()),
            sections.insert(vlans_section()),
        ])
    }

    fn header_view(&self) -> Option<Element<'_, crate::pages::Message>> {
        let cards = self.snapshot.as_ref().map(|snapshot| &snapshot.cards);
        let has_free_card =
            cards.is_some_and(|cards| cards.iter().any(|card| card.bridge.is_none()));
        let has_parent = has_free_card
            || self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.bridges.is_empty());

        widget::row::with_capacity(2)
            .push(
                widget::button::standard(fl!("bridges", "create"))
                    .on_press_maybe(self.snapshot.is_some().then_some(Message::NewBridge)),
            )
            .push(
                widget::button::standard(fl!("vlans", "add"))
                    .on_press_maybe(has_parent.then_some(Message::NewVlan)),
            )
            .spacing(cosmic::theme::spacing().space_xs)
            .apply(widget::container)
            .width(Length::Fill)
            .align_x(Alignment::End)
            .apply(Element::from)
            .map(crate::pages::Message::Bridges)
            .apply(Some)
    }

    // WMDE: Escape and closing the dialog window cancel the dialog, as its cancel button does.
    fn dialog_cancel(&self) -> Option<crate::pages::Message> {
        let message = if self.ip_editor.is_some() {
            Message::IpEditor(ip_settings::Message::Cancel)
        } else {
            self.dialog.as_ref().map(|_| Message::CancelDialog)?
        };
        Some(crate::pages::Message::Bridges(message))
    }

    fn dialog(&self) -> Option<Element<'_, crate::pages::Message>> {
        if let Some(editor) = self.ip_editor.as_ref() {
            return Some(
                editor
                    .view()
                    .map(Message::IpEditor)
                    .map(crate::pages::Message::Bridges),
            );
        }

        let dialog = self.dialog.as_ref()?;
        let view = match dialog {
            Dialog::Bridge(form) => self.bridge_dialog(form),
            Dialog::Vlan(form) => self.vlan_dialog(form),
            Dialog::Confirm {
                title,
                body,
                button,
                ..
            } => {
                let mut dialog = widget::dialog()
                    .title(title.as_str())
                    .body(body.as_str())
                    .primary_action(
                        widget::button::destructive(button.as_str())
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

        Some(view.map(crate::pages::Message::Bridges))
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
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
                .apply(crate::pages::Message::Bridges)
        })
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        if let Some(cancel) = self.nm_task.take() {
            _ = cancel.send(());
        }

        self.nm = None;
        self.snapshot = None;
        self.dialog = None;
        self.ip_editor = None;
        self.menu = None;
        self.error = None;
        self.busy = false;
        self.pending_revoke = None;

        Task::none()
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        match message {
            Message::NetworkManagerConnect(nm) => return self.connect(nm),

            Message::Loaded(snapshot) => {
                if let Some(uuid) = &self.menu
                    && !snapshot.bridges.iter().any(|bridge| &bridge.uuid == uuid)
                    && !snapshot.vlans.iter().any(|vlan| &vlan.uuid == uuid)
                {
                    self.menu = None;
                }
                self.snapshot = Some(snapshot);
            }

            Message::Error(why) => tracing::error!(why, "bridges and VLAN"),

            Message::NewBridge => {
                let Some(snapshot) = self.snapshot.as_ref() else {
                    return Task::none();
                };

                let cards: Vec<nm::Card> = snapshot
                    .cards
                    .iter()
                    .filter(|card| card.bridge.is_none())
                    .cloned()
                    .collect();
                let mut choices: Vec<String> =
                    cards.iter().map(|card| card.interface.clone()).collect();
                choices.push(fl!("bridges", "no-port"));

                self.error = None;
                self.dialog = Some(Dialog::Bridge(BridgeForm {
                    name: nm::free_bridge_name(&snapshot.taken),
                    cards,
                    choices,
                    port: 0,
                    copy_ip: true,
                    allow_vms: true,
                }));
            }

            Message::NewVlan => {
                let Some(snapshot) = self.snapshot.as_ref() else {
                    return Task::none();
                };

                let parents: Vec<String> = snapshot
                    .cards
                    .iter()
                    .filter(|card| card.bridge.is_none())
                    .map(|card| card.interface.clone())
                    .chain(
                        snapshot
                            .bridges
                            .iter()
                            .map(|bridge| bridge.interface.clone()),
                    )
                    .collect();
                if parents.is_empty() {
                    return Task::none();
                }

                self.error = None;
                self.dialog = Some(Dialog::Vlan(VlanForm {
                    parents,
                    parent: 0,
                    number: String::new(),
                    name: String::new(),
                    name_edited: false,
                }));
            }

            Message::Name(name) => match self.dialog.as_mut() {
                Some(Dialog::Bridge(form)) => form.name = name,
                Some(Dialog::Vlan(form)) => {
                    form.name = name;
                    form.name_edited = true;
                }
                _ => (),
            },

            Message::Port(port) => {
                if let Some(Dialog::Bridge(form)) = self.dialog.as_mut() {
                    form.port = port;
                }
            }

            Message::CopyIp(copy_ip) => {
                if let Some(Dialog::Bridge(form)) = self.dialog.as_mut() {
                    form.copy_ip = copy_ip;
                }
            }

            Message::AllowVms(allow) => {
                if let Some(Dialog::Bridge(form)) = self.dialog.as_mut() {
                    form.allow_vms = allow;
                }
            }

            Message::Acl(bridge, allow) => return self.set_acl(bridge, allow),

            Message::AclDone(result) => {
                match result {
                    Ok(()) | Err(acl::Failure::Cancelled) => (),
                    Err(acl::Failure::NotAuthorized) => {
                        self.error = Some(fl!("bridges-error", "acl-not-authorized"));
                    }
                    Err(acl::Failure::Failed) => self.error = Some(fl!("bridges-error", "acl")),
                }
                return self.reload();
            }

            Message::Reload => return self.reload(),

            Message::Parent(parent) => {
                if let Some(Dialog::Vlan(form)) = self.dialog.as_mut() {
                    form.parent = parent;
                    form.suggest_name();
                }
            }

            Message::Number(number) => {
                if let Some(Dialog::Vlan(form)) = self.dialog.as_mut() {
                    form.number = number;
                    form.suggest_name();
                }
            }

            Message::Create => return self.create(),

            Message::Created(Ok(open)) => {
                let qemu = self.snapshot.as_ref().is_some_and(|snapshot| snapshot.qemu);
                let allow = match self.dialog.take() {
                    Some(Dialog::Bridge(form)) if form.allow_vms && qemu => Some(form.name),
                    _ => None,
                };
                self.busy = false;
                if let Some(bridge) = allow {
                    return self.set_acl(bridge, true);
                }
                if let Some(uuid) = open {
                    return self.update(Message::IpSettings(uuid));
                }
            }

            Message::Created(Err(why)) => {
                tracing::error!(why, "failed to create the link");
                self.busy = false;
                self.error = Some(fl!("bridges-error", "create"));
            }

            Message::Connect(uuid) => {
                self.menu = None;
                return self.run(move |nm| async move { nm::connect(&nm, &uuid).await });
            }

            Message::Disconnect(uuid) => {
                self.menu = None;
                return self
                    .run(move |nm| async move { network_manager::deactivate(&nm, &uuid).await });
            }

            Message::Dismantle(uuid) => {
                self.menu = None;
                let Some(snapshot) = self.snapshot.as_ref() else {
                    return Task::none();
                };
                let Some(bridge) = snapshot.bridges.iter().find(|bridge| bridge.uuid == uuid)
                else {
                    return Task::none();
                };

                let mut body = if bridge.ports.is_empty() {
                    fl!("dismantle-dialog", "no-cards")
                } else {
                    fl!("dismantle-dialog", "cards", cards = bridge.ports.join(", "))
                };
                if bridge.has_guests {
                    body.push('\n');
                    body.push_str(&fl!("dismantle-dialog", "guests"));
                }
                let vlans: Vec<&str> = snapshot
                    .vlans
                    .iter()
                    .filter(|vlan| vlan.parent == bridge.interface)
                    .map(|vlan| vlan.interface.as_str())
                    .collect();
                if !vlans.is_empty() {
                    body.push('\n');
                    body.push_str(&fl!("dismantle-dialog", "vlans", vlans = vlans.join(", ")));
                }
                let revoke = bridge.acl.own_line.then(|| bridge.interface.clone());
                if revoke.is_some() {
                    body.push('\n');
                    body.push_str(&fl!("dismantle-dialog", "acl"));
                }

                self.error = None;
                self.dialog = Some(Dialog::Confirm {
                    action: Action::Dismantle(uuid, revoke),
                    title: fl!("dismantle-dialog", name = bridge.interface.as_str()),
                    body,
                    button: fl!("dismantle-dialog", "confirm"),
                });
            }

            Message::RemoveVlan(uuid) => {
                self.menu = None;
                let Some(vlan) = self
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.vlans.iter().find(|vlan| vlan.uuid == uuid))
                else {
                    return Task::none();
                };

                self.error = None;
                self.dialog = Some(Dialog::Confirm {
                    action: Action::RemoveVlan(uuid),
                    title: fl!("remove-vlan-dialog", name = vlan.interface.as_str()),
                    body: fl!("remove-vlan-dialog", "body"),
                    button: fl!("remove"),
                });
            }

            Message::Confirm => {
                let Some(Dialog::Confirm { action, .. }) = self.dialog.as_ref() else {
                    return Task::none();
                };

                self.busy = true;
                return match action.clone() {
                    Action::Dismantle(uuid, revoke) => {
                        self.pending_revoke = revoke;
                        self.run(move |nm| async move { nm::dismantle_bridge(&nm, &uuid).await })
                    }
                    Action::RemoveVlan(uuid) => {
                        self.run(move |nm| async move { nm::remove(&nm, &uuid).await })
                    }
                };
            }

            Message::Done(Ok(())) => {
                self.busy = false;
                self.dialog = None;
                self.error = None;
                if let Some(bridge) = self.pending_revoke.take() {
                    return self.set_acl(bridge, false);
                }
            }

            Message::Done(Err(why)) => {
                tracing::error!(why, "bridges and VLAN action failed");
                self.pending_revoke = None;
                self.busy = false;
                self.error = Some(fl!("bridges-error", "action"));
            }

            Message::IpSettings(uuid) => {
                self.menu = None;
                if let Some(nm) = self.nm.clone() {
                    return ip_settings::open(nm, uuid)
                        .map(|message| Message::IpEditor(message).into());
                }
            }

            Message::IpEditor(message) => {
                return ip_settings::update(&mut self.ip_editor, self.nm.as_ref(), message)
                    .map(|message| Message::IpEditor(message).into());
            }

            Message::Menu(uuid) => self.menu = uuid,

            Message::CancelDialog => {
                if !self.busy {
                    self.dialog = None;
                    self.error = None;
                }
            }
        }

        Task::none()
    }

    fn create(&mut self) -> Task<crate::app::Message> {
        if self.busy {
            return Task::none();
        }
        let (Some(nm), Some(snapshot)) = (self.nm.clone(), self.snapshot.as_ref()) else {
            return Task::none();
        };

        let task = match self.dialog.as_ref() {
            Some(Dialog::Bridge(form)) => {
                if form.problem(snapshot).is_some() {
                    return Task::none();
                }
                let request = nm::NewBridge {
                    name: form.name.clone(),
                    port: form.cards.get(form.port).cloned(),
                    copy_ip: form.copy_ip,
                };
                cosmic::task::future(async move {
                    let result = nm::create_bridge(&nm, request)
                        .await
                        .map(|_| None)
                        .map_err(|why| why.to_string());
                    Message::Created(result)
                })
            }
            Some(Dialog::Vlan(form)) => {
                let Ok(number) = form.problem(snapshot) else {
                    return Task::none();
                };
                let parent = form.parents[form.parent].clone();
                let name = form.name.clone();
                // A new VLAN opens its IP settings: a VLAN rarely has DHCP of its own.
                cosmic::task::future(async move {
                    let result = nm::create_vlan(&nm, &parent, number, &name)
                        .await
                        .map(Some)
                        .map_err(|why| why.to_string());
                    Message::Created(result)
                })
            }
            _ => return Task::none(),
        };

        self.busy = true;
        self.error = None;
        task
    }

    /// Runs one NetworkManager action and reports it with `Done`.
    fn run<F, Fut>(&mut self, action: F) -> Task<crate::app::Message>
    where
        F: FnOnce(nmrs::NetworkManager) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), network_manager::Error>> + Send + 'static,
    {
        let Some(nm) = self.nm.clone() else {
            return Task::none();
        };

        cosmic::task::future(async move {
            Message::Done(action(nm).await.map_err(|why| why.to_string()))
        })
    }

    /// Asks pkexec to add or remove the bridge's `allow` line.
    fn set_acl(&mut self, bridge: String, allow: bool) -> Task<crate::app::Message> {
        self.error = None;
        cosmic::task::future(async move { Message::AclDone(acl::set(&bridge, allow).await) })
    }

    fn reload(&self) -> Task<crate::app::Message> {
        let Some(nm) = self.nm.clone() else {
            return Task::none();
        };
        cosmic::task::future(load(nm))
    }

    fn connect(&mut self, nm: nmrs::NetworkManager) -> Task<crate::app::Message> {
        if self.nm_task.is_some() {
            return Task::none();
        }

        self.nm = Some(nm.clone());

        let (canceller, task) = crate::utils::forward_event_loop(move |mut sender| async move {
            _ = sender
                .send(crate::pages::Message::Bridges(load(nm.clone()).await))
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
                    .send(crate::pages::Message::Bridges(load(nm.clone()).await))
                    .await;
            }
        });

        self.nm_task = Some(canceller);
        task.map(crate::app::Message::from)
    }

    fn bridge_dialog<'a>(&'a self, form: &'a BridgeForm) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let problem = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| form.problem(snapshot));
        let has_port = form.port < form.cards.len();

        let mut list = widget::list_column()
            .add(settings::item(
                fl!("bridge-dialog", "name"),
                widget::text_input("", form.name.as_str())
                    .on_input(Message::Name)
                    .width(Length::Fixed(220.0)),
            ))
            .add(settings::item(
                fl!("bridge-dialog", "port"),
                widget::dropdown(form.choices.as_slice(), Some(form.port), Message::Port),
            ));

        if has_port {
            list = list.add(
                settings::item::builder(fl!("bridge-dialog", "copy-ip"))
                    .toggler(form.copy_ip, Message::CopyIp),
            );
        }

        if self.snapshot.as_ref().is_some_and(|snapshot| snapshot.qemu) {
            list = list.add(
                settings::item::builder(fl!("bridge-dialog", "allow-vms"))
                    .toggler(form.allow_vms, Message::AllowVms),
            );
        }

        let note = if has_port {
            fl!("bridges", "wifi-note")
        } else {
            fl!("bridge-dialog", "no-port-note")
        };

        let mut control = widget::column::with_capacity(3)
            .spacing(spacing.space_s)
            .push(list)
            .push(widget::text::caption(note));

        if let Some(message) = problem.as_ref().or(self.error.as_ref()) {
            control = control.push(error_text(message));
        }

        widget::dialog()
            .title(fl!("bridge-dialog"))
            .control(control)
            .primary_action(
                widget::button::suggested(fl!("bridge-dialog", "create"))
                    .on_press_maybe((problem.is_none() && !self.busy).then_some(Message::Create)),
            )
            .secondary_action(
                widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
            )
            .into()
    }

    fn vlan_dialog<'a>(&'a self, form: &'a VlanForm) -> Element<'a, Message> {
        let spacing = cosmic::theme::spacing();
        let problem = self
            .snapshot
            .as_ref()
            .map(|snapshot| form.problem(snapshot));
        let ready = matches!(problem, Some(Ok(_)));

        let list = widget::list_column()
            .add(settings::item(
                fl!("vlan-dialog", "parent"),
                widget::dropdown(form.parents.as_slice(), Some(form.parent), Message::Parent),
            ))
            .add(settings::item(
                fl!("vlan-dialog", "number"),
                widget::text_input("1-4094", form.number.as_str())
                    .on_input(Message::Number)
                    .width(Length::Fixed(220.0)),
            ))
            .add(settings::item(
                fl!("vlan-dialog", "name"),
                widget::text_input("", form.name.as_str())
                    .on_input(Message::Name)
                    .width(Length::Fixed(220.0)),
            ));

        let mut control = widget::column::with_capacity(2)
            .spacing(spacing.space_s)
            .push(list);

        let message = match problem {
            Some(Err(Some(message))) => Some(message),
            _ => self.error.clone(),
        };
        if let Some(message) = message {
            control = control.push(error_text(&message));
        }

        widget::dialog()
            .title(fl!("vlan-dialog"))
            .control(control)
            .primary_action(
                widget::button::suggested(fl!("vlan-dialog", "add"))
                    .on_press_maybe((ready && !self.busy).then_some(Message::Create)),
            )
            .secondary_action(
                widget::button::standard(fl!("cancel")).on_press(Message::CancelDialog),
            )
            .into()
    }

    /// The controls of one row: the state or a connect button, and the row's menu.
    fn row_controls<'a>(
        &'a self,
        texts: &RowTexts<'a>,
        uuid: &Arc<str>,
        active: bool,
        menu: Vec<(Message, &'a str)>,
    ) -> Element<'a, Message> {
        let state: Element<'_, Message> = if active {
            widget::text::body(texts.connected)
                .align_y(Alignment::Center)
                .into()
        } else {
            widget::button::text(texts.connect)
                .on_press_maybe((!self.busy).then(|| Message::Connect(uuid.clone())))
                .into()
        };

        let more = widget::button::icon(widget::icon::from_name("view-more-symbolic"));
        let more: Element<'_, Message> = if self.menu.as_ref() == Some(uuid) {
            let items = menu.into_iter().fold(
                widget::column::with_capacity(3),
                |column, (message, text)| column.push(menu_button(message, text)),
            );

            widget::popover(more.on_press(Message::Menu(None)))
                .position(widget::popover::Position::Bottom)
                .on_close(Message::Menu(None))
                .popup(
                    items
                        .width(Length::Fixed(200.0))
                        .apply(widget::container)
                        .padding(cosmic::theme::spacing().space_xxs)
                        .class(cosmic::theme::Container::Dropdown),
                )
                .into()
        } else {
            widget::tooltip(
                more.on_press(Message::Menu(Some(uuid.clone()))),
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

/// Labels every row of a list shares, prepared with the section.
struct RowTexts<'a> {
    connect: &'a str,
    connected: &'a str,
    more: &'a str,
}

impl BridgeForm {
    /// Why the bridge cannot be made yet, as the dialog shows it.
    fn problem(&self, snapshot: &nm::Snapshot) -> Option<String> {
        // QEMU's ACL reads `all` as every bridge: such a bridge could never be allowed alone.
        if self.name == "all" {
            return Some(fl!("bridges-error", "name-all"));
        }
        name_problem(&self.name, snapshot)
    }
}

impl VlanForm {
    /// The VLAN number, or why the VLAN cannot be made yet; `Err(None)` while a field is empty.
    fn problem(&self, snapshot: &nm::Snapshot) -> Result<u16, Option<String>> {
        if self.number.trim().is_empty() {
            return Err(None);
        }

        // The number first: a bad one also empties the suggested name.
        let number = self
            .number
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|number| (1..=nm::VLAN_MAX).contains(number))
            .ok_or_else(|| Some(fl!("bridges-error", "number")))?;

        if self.name.is_empty() {
            return Err(None);
        }

        match name_problem(&self.name, snapshot) {
            Some(problem) => Err(Some(problem)),
            None => Ok(number),
        }
    }

    /// Keeps the name at `<parent>.<number>` until the user types one.
    fn suggest_name(&mut self) {
        if self.name_edited {
            return;
        }

        self.name = match self.number.trim().parse::<u16>() {
            Ok(number) if (1..=nm::VLAN_MAX).contains(&number) => {
                nm::vlan_interface_name(&self.parents[self.parent], number)
            }
            _ => String::new(),
        };
    }
}

fn name_problem(name: &str, snapshot: &nm::Snapshot) -> Option<String> {
    if !nm::valid_interface_name(name) {
        Some(fl!("bridges-error", "name"))
    } else if snapshot.taken.contains(name) {
        Some(fl!("bridges-error", "name-taken"))
    } else {
        None
    }
}

fn bridges_section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        title = fl!("bridges");
        none = fl!("bridges", "none");
        note = fl!("bridges", "wifi-note");
        no_port = fl!("bridges", "no-port");
        acl_unreadable = fl!("bridges", "acl-unreadable");
        ip_settings = fl!("ip-settings");
        dismantle = fl!("bridges", "dismantle");
        connect = fl!("connect");
        connected = fl!("connected");
        more = fl!("more-options");
    });

    Section::default()
        .title(fl!("bridges"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let Some(snapshot) = page.snapshot.as_ref() else {
                return widget::space().into();
            };

            let mut list = settings::section().title(&*descriptions[title]);
            if snapshot.bridges.is_empty() {
                list = list.add(settings::item_row(vec![
                    widget::text::body(&*descriptions[none]).into(),
                ]));
            }

            let texts = RowTexts {
                connect: &descriptions[connect],
                connected: &descriptions[connected],
                more: &descriptions[more],
            };

            for bridge in &snapshot.bridges {
                let ports = if bridge.ports.is_empty() {
                    descriptions[no_port].to_string()
                } else {
                    fl!("bridges", "port", card = bridge.ports.join(", "))
                };

                let menu = vec![
                    (
                        Message::IpSettings(bridge.uuid.clone()),
                        &*descriptions[ip_settings],
                    ),
                    (
                        Message::Dismantle(bridge.uuid.clone()),
                        &*descriptions[dismantle],
                    ),
                ];

                list = list.add(
                    settings::item::builder(bridge.interface.as_str())
                        .description(ports)
                        .control(page.row_controls(&texts, &bridge.uuid, bridge.active, menu)),
                );

                if snapshot.qemu {
                    list = list.add(acl_row(snapshot, bridge, &descriptions[acl_unreadable]));
                }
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
                .map(crate::pages::Message::Bridges)
        })
}

fn vlans_section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        title = fl!("vlans");
        none = fl!("vlans", "none");
        ip_settings = fl!("ip-settings");
        disconnect = fl!("disconnect");
        remove = fl!("remove");
        connect = fl!("connect");
        connected = fl!("connected");
        more = fl!("more-options");
    });

    Section::default()
        .title(fl!("vlans"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let Some(snapshot) = page.snapshot.as_ref() else {
                return widget::space().into();
            };

            let mut list = settings::section().title(&*descriptions[title]);
            if snapshot.vlans.is_empty() {
                list = list.add(settings::item_row(vec![
                    widget::text::body(&*descriptions[none]).into(),
                ]));
            }

            let texts = RowTexts {
                connect: &descriptions[connect],
                connected: &descriptions[connected],
                more: &descriptions[more],
            };

            for vlan in &snapshot.vlans {
                let mut menu = vec![(
                    Message::IpSettings(vlan.uuid.clone()),
                    &*descriptions[ip_settings],
                )];
                if vlan.active {
                    menu.push((
                        Message::Disconnect(vlan.uuid.clone()),
                        &*descriptions[disconnect],
                    ));
                }
                menu.push((
                    Message::RemoveVlan(vlan.uuid.clone()),
                    &*descriptions[remove],
                ));

                list = list.add(
                    settings::item::builder(vlan.interface.as_str())
                        .description(fl!(
                            "vlans",
                            "on",
                            number = vlan.number,
                            parent = vlan.parent.as_str()
                        ))
                        .control(page.row_controls(&texts, &vlan.uuid, vlan.active, menu)),
                );
            }

            Element::from(list).map(crate::pages::Message::Bridges)
        })
}

/// The row under a bridge that lets virtual machines use it. The switch is live only while the
/// bridge's own `allow` line decides; an `allow all` or a `deny` rule elsewhere is named instead.
fn acl_row<'a>(
    snapshot: &nm::Snapshot,
    bridge: &nm::Bridge,
    unreadable: &'a str,
) -> widget::list::ListButton<'a, Message> {
    let access = bridge.acl;
    let note = if snapshot.acl_unreadable {
        Some(unreadable.to_owned())
    } else if access.allowed && !access.own_line {
        Some(fl!("bridges", "acl-all"))
    } else if access.own_line && !access.allowed {
        Some(fl!("bridges", "acl-denied"))
    } else {
        None
    };

    let live = !snapshot.acl_unreadable && access.allowed == access.own_line;
    let name = bridge.interface.clone();
    let mut item = settings::item::builder(fl!(
        "bridges",
        "allow-vms",
        name = bridge.interface.as_str()
    ));
    if let Some(note) = note {
        item = item.description(note);
    }

    item.toggler_maybe(
        access.allowed,
        live.then_some(move |allow| Message::Acl(name.clone(), allow)),
    )
}

/// The `Loaded` message with the state as NetworkManager and the ACL file have it now.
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
