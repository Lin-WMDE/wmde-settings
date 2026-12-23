// Copyright 2024 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only
//
use std::collections::BTreeSet;
use std::str::FromStr;
use std::time::Duration;

use super::{ShortcutMessage, ShortcutModel, catalog};

use cosmic::app::ContextDrawer;
use cosmic::desktop::IconSourceExt;
use cosmic::iced::keyboard::key::Named;
use cosmic::iced::keyboard::{Key, Location, Modifiers};
use cosmic::iced::platform_specific::shell::wayland::commands::keyboard_shortcuts_inhibit;
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, button, icon};
use cosmic::{Apply, Element, Task};
use cosmic_settings_config::Binding;
use cosmic_settings_config::shortcuts::{Action, Shortcuts};
use cosmic_settings_page::{self as page, Section, section};
use slab::Slab;
use slotmap::{Key as SlotKey, SlotMap};

pub struct Page {
    entity: page::Entity,
    model: super::Model,
    add_shortcut: AddShortcut,
    replace_dialog: Vec<(Binding, Action, String)>,
    /// WMDE: a shortcut of the system is disabled, so there is something to bring back.
    stock_disabled: bool,
    /// WMDE: the keys of the system's own custom shortcuts that other actions have, with the
    /// names of those shortcuts.
    stock_taken: Vec<(Binding, String)>,
    task_id: widget::Id,
    name_id: widget::Id,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            entity: page::Entity::null(),
            model: super::Model::default().custom().actions(bindings),
            add_shortcut: AddShortcut::default(),
            replace_dialog: Vec::new(),
            stock_disabled: false,
            stock_taken: Vec::new(),
            task_id: widget::Id::unique(),
            name_id: widget::Id::unique(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    /// Adds a new key binding input
    AddKeybinding,
    /// Add a new custom shortcut to the config
    AddShortcut,
    /// Update the Task text input
    TaskInput(String),
    /// Toggle editing of the key text input
    EditCombination,
    /// Toggle editability of the key text input
    KeyEditing(usize, bool),
    /// Update the key text input
    KeyInput(usize, String),
    /// Update the name text input
    NameInput(String),
    /// Enter key pressed in the name text input
    NameSubmit,
    /// Apply a requested shortcut replace operation
    ReplaceApply,
    /// Cancel a requested shortcut replace operation
    ReplaceCancel,
    /// Bring back the disabled shortcuts of the system
    RestoreStock,
    /// Emit a generic shortcut message
    Shortcut(ShortcutMessage),
    /// Open the add shortcut context drawer
    ShortcutContext,
    /// Narrow the list of things that can be bound
    CatalogSearch(String),
    /// Fill the name and the command from the picked entry
    CatalogPick(usize),
    TabPressed,
    ModifiersChanged(Modifiers),
    KeyReleased(u32, Key, Location),
    KeyPressed(u32, Key, Location, Modifiers),
}

/// How many matches the picker shows before asking for a narrower search.
const CATALOG_SHOWN: usize = 8;

#[derive(Default)]
struct AddShortcut {
    pub active: bool,
    pub editing: Option<usize>,
    pub name: String,
    pub task: String,
    pub keys: Slab<(String, widget::Id)>,
    pub binding: Binding,
    /// WMDE: what can be bound, read from installed desktop entries when the
    /// drawer opens.
    pub catalog: Vec<catalog::Entry>,
    pub search: String,
}

impl AddShortcut {
    pub fn enable(&mut self) {
        self.active = true;
        self.name.clear();
        self.task.clear();
        self.search.clear();

        if self.keys.is_empty() {
            self.keys.insert((String::new(), widget::Id::unique()));
        } else {
            while self.keys.len() > 1 {
                self.keys.remove(self.keys.len() - 1);
            }

            self.keys[0].0.clear();
        }
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        // WMDE: the key subscription ends with the edit, but an event queued before that, such
        // as the release of Super, still arrives.
        if self.add_shortcut.editing.is_none()
            && matches!(
                message,
                Message::ModifiersChanged(..) | Message::KeyPressed(..) | Message::KeyReleased(..)
            )
        {
            return Task::none();
        }

        match message {
            Message::TaskInput(text) => {
                self.add_shortcut.task = text;
            }

            Message::KeyInput(..) => {}

            Message::KeyEditing(id, enable) => {
                if enable {
                    self.add_shortcut.editing = Some(id);
                    // WMDE: the release of the last combination's modifiers comes after its
                    // edit has ended, so they would be added to the next one.
                    self.add_shortcut.binding = Binding::default();
                    return keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard();
                } else if self.add_shortcut.editing == Some(id) {
                    self.add_shortcut.editing = None;

                    return Task::batch(vec![
                        widget::text_input::focus(widget::Id::unique()),
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                    ]);
                }
            }

            Message::NameInput(text) => {
                self.add_shortcut.name = text;
            }

            Message::AddKeybinding => return self.add_keybinding(),

            Message::AddShortcut => {
                let name = self.add_shortcut.name.trim();
                let task = self.add_shortcut.task.trim();

                if name.is_empty() || task.is_empty() {
                    return Task::none();
                }

                let mut addable_bindings = Vec::new();

                for (index, (keys, id)) in &self.add_shortcut.keys {
                    if !keys.is_empty() {
                        continue;
                    }

                    addable_bindings.push((index, id.clone()));
                }

                if let Some((index, binding)) = addable_bindings.first() {
                    self.add_shortcut.editing = Some(*index);
                    return Task::batch(vec![
                        widget::text_input::focus(binding.clone()),
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                    ]);
                } else {
                    // make a new empty binding if none exist
                    let new_id = widget::Id::unique();
                    self.add_shortcut.editing = Some(
                        self.add_shortcut
                            .keys
                            .insert((String::new(), new_id.clone())),
                    );
                    return Task::batch(vec![
                        widget::text_input::focus(new_id.clone()),
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard(),
                    ]);
                }
            }

            Message::EditCombination => {
                if let Some((slab_index, (_, id))) = self.add_shortcut.keys.iter().next() {
                    self.add_shortcut.editing = Some(slab_index);
                    return Task::batch(vec![
                        widget::text_input::focus(id.clone()),
                        widget::text_input::select_all(id.clone()),
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard(),
                    ]);
                }
            }

            Message::NameSubmit => {
                if !self.add_shortcut.name.trim().is_empty() {
                    return widget::text_input::focus(self.task_id.clone());
                }
            }

            Message::ReplaceApply => {
                if let Some((binding, ..)) = self.replace_dialog.pop() {
                    self.add_shortcut(binding, true);

                    if self.replace_dialog.is_empty() {
                        self.add_shortcut = Default::default();
                        _ = self.model.on_enter();
                    }
                }
            }

            Message::ReplaceCancel => {
                _ = self.replace_dialog.pop();
                if self.replace_dialog.is_empty() {
                    self.add_shortcut = Default::default();
                    _ = self.model.on_enter();
                }
            }

            Message::Shortcut(message) => {
                if let ShortcutMessage::ShowShortcut(..) = message {
                    self.add_shortcut.active = false;
                }

                let task = self.model.update(message);
                if self.refresh_stock() {
                    self.reload_rows();
                    return Task::batch(vec![
                        task,
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                    ]);
                }
                return task;
            }

            Message::RestoreStock => {
                let mut custom = self.model.shortcuts_config();
                for binding in self.disabled_stock() {
                    custom.0.remove(&binding);
                }
                self.model.shortcuts_config_set(custom);
                _ = self.model.on_enter();
                self.refresh_stock();
                return keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard();
            }

            Message::CatalogSearch(search) => {
                self.add_shortcut.search = search;
            }

            Message::CatalogPick(index) => {
                if let Some(entry) = self.add_shortcut.catalog.get(index) {
                    self.add_shortcut.name = entry.name.clone();
                    self.add_shortcut.task = entry.command.clone();
                }
            }

            Message::ShortcutContext => {
                let name_id = self.name_id.clone();
                // WMDE: a shortcut left open would take what is typed into the form.
                let close_shortcut = self.model.on_context_drawer_close();
                self.add_shortcut.enable();
                // Reading the disk here rather than on every view: the drawer is the
                // only place the list is needed, and it is opened deliberately.
                self.add_shortcut.catalog =
                    catalog::load(&cosmic::desktop::fde::get_languages_from_env());
                return Task::batch(vec![
                    close_shortcut,
                    cosmic::task::message(crate::app::Message::OpenContextDrawer(self.entity)),
                    // XX hack: wait a bit before focusing the input to avoid it being ignored before it exists
                    cosmic::task::future(async move {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    })
                    .then(move |_: ()| widget::text_input::focus(name_id.clone())),
                ]);
            }

            Message::ModifiersChanged(modifiers) => {
                if self.add_shortcut.active {
                    let mut cfg_modifiers = cosmic_settings_config::shortcuts::Modifiers::new();
                    if modifiers.alt() {
                        cfg_modifiers = cfg_modifiers.alt()
                    }
                    if modifiers.control() {
                        cfg_modifiers = cfg_modifiers.ctrl()
                    }
                    if modifiers.shift() {
                        cfg_modifiers = cfg_modifiers.shift()
                    }
                    if modifiers.logo() {
                        cfg_modifiers = cfg_modifiers.logo()
                    }
                    let old =
                        std::mem::replace(&mut self.add_shortcut.binding.modifiers, cfg_modifiers);

                    if self.add_shortcut.binding.keycode.is_none() && modifiers.is_empty() {
                        if old.logo {
                            // XX for now avoid applying the keycode
                            let binding = Binding {
                                modifiers: self.add_shortcut.binding.modifiers.clone(),
                                key: self.add_shortcut.binding.key,
                                keycode: None,
                                description: None,
                            };
                            let Some(k) = self
                                .add_shortcut
                                .keys
                                .get_mut(self.add_shortcut.editing.unwrap())
                            else {
                                return keyboard_shortcuts_inhibit::inhibit_shortcuts(false)
                                    .discard();
                            };
                            k.0 = binding.to_string();

                            if self.add_shortcut.name.trim().is_empty()
                                || self.add_shortcut.task.trim().is_empty()
                            {
                                return Task::batch(vec![
                                    widget::text_input::focus(widget::Id::unique()),
                                    keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                                ]);
                            }
                            self.add_shortcut(binding, false);
                            _ = self.model.on_enter();

                            return Task::batch(vec![
                                widget::text_input::focus(widget::Id::unique()),
                                keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                            ]);
                        } else if old.alt || old.ctrl || old.shift {
                            self.add_shortcut = Default::default();
                            _ = self.model.on_enter();

                            return Task::batch(vec![
                                keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                            ]);
                        }
                    }
                    if let Some(k) = self
                        .add_shortcut
                        .keys
                        .get_mut(self.add_shortcut.editing.unwrap())
                    {
                        k.0 = self.add_shortcut.binding.to_string();
                    }
                }
            }
            // libcosmic requires we set on_tab() and manually process here
            // otherwise it'll consume the tab key event for navigation
            Message::TabPressed => {
                if self.add_shortcut.editing.is_some() && self.add_shortcut.active {
                    self.add_shortcut.binding.key = Some(xkeysym::Keysym::Tab);
                    self.add_shortcut.binding.keycode = Some(0);
                    if let Some(k) = self
                        .add_shortcut
                        .keys
                        .get_mut(self.add_shortcut.editing.unwrap())
                    {
                        k.0 = self.add_shortcut.binding.to_string();
                    }
                    return self.update(Message::KeyReleased(
                        0,
                        Key::Named(Named::Tab),
                        Location::Standard,
                    ));
                }
            }
            Message::KeyReleased(keycode, _, _) => {
                // if the currently selected shortcut matches, finish selecting shortcut
                if self.add_shortcut.editing.is_some()
                    && self.add_shortcut.active
                    && self.add_shortcut.binding.key.is_some()
                    && self
                        .add_shortcut
                        .binding
                        .keycode
                        .is_some_and(|k| k == keycode)
                    && self.add_shortcut.binding.modifiers
                        != cosmic_settings_config::shortcuts::Modifiers::new()
                    || self.add_shortcut.binding.key.is_some_and(|key| {
                        !cosmic_settings_config::shortcuts::is_forbidden_unmodified_keysym(key)
                    })
                {
                    // XX for now avoid applying the keycode
                    let binding = Binding {
                        modifiers: self.add_shortcut.binding.modifiers.clone(),
                        key: self.add_shortcut.binding.key,
                        keycode: None,
                        description: None,
                    };
                    let Some(k) = self
                        .add_shortcut
                        .keys
                        .get_mut(self.add_shortcut.editing.unwrap())
                    else {
                        return keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard();
                    };
                    k.0 = binding.to_string();

                    if self.add_shortcut.name.trim().is_empty()
                        || self.add_shortcut.task.trim().is_empty()
                    {
                        return Task::batch(vec![
                            widget::text_input::focus(widget::Id::unique()),
                            keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                        ]);
                    }
                    self.add_shortcut(binding, false);
                    _ = self.model.on_enter();

                    return Task::batch(vec![
                        widget::text_input::focus(widget::Id::unique()),
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                    ]);
                }
            }
            Message::KeyPressed(keycode, unmodified_keysym, location, modifiers) => {
                if unmodified_keysym == Key::Named(Named::Escape) && modifiers.is_empty() {
                    self.add_shortcut.editing = None;
                    return Task::batch(vec![
                        widget::text_input::focus(widget::Id::unique()),
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                    ]);
                }
                if self.add_shortcut.active {
                    self.add_shortcut.binding.keycode = Some(keycode);
                    self.add_shortcut.binding.key =
                        super::keys::keysym(keycode, unmodified_keysym, location);
                    if let Some(k) = self
                        .add_shortcut
                        .keys
                        .get_mut(self.add_shortcut.editing.unwrap())
                    {
                        k.0 = self.add_shortcut.binding.to_string();
                    }
                }
            }
        }

        Task::none()
    }

    fn add_keybinding(&mut self) -> Task<crate::app::Message> {
        // If an empty entry exists, focus it instead of creating a new input.
        for (_, (binding, id)) in &mut self.add_shortcut.keys {
            if Binding::from_str(binding).is_ok() {
                continue;
            }

            binding.clear();

            return Task::batch(vec![
                widget::text_input::focus(id.clone()),
                keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard(),
            ]);
        }

        let new_id = widget::Id::unique();
        self.add_shortcut.editing = Some(
            self.add_shortcut
                .keys
                .insert((String::new(), new_id.clone())),
        );

        Task::batch(vec![
            widget::text_input::focus(new_id.clone()),
            widget::text_input::select_all(new_id),
            keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard(),
        ])
    }

    /// Picks what to bind: an installed application, or an action one declares.
    ///
    /// Fills the two fields below rather than replacing them, so that a picked
    /// command can still be edited and a command nothing declares can still be
    /// typed by hand.
    fn catalog_picker(&self) -> Element<'_, Message> {
        let search = self.add_shortcut.search.to_lowercase();
        let matched: Vec<(usize, &catalog::Entry)> = self
            .add_shortcut
            .catalog
            .iter()
            .enumerate()
            .filter(|(_, entry)| search.is_empty() || entry.matches(&search))
            .collect();

        let mut list = widget::list_column();
        for (index, entry) in matched.iter().take(CATALOG_SHOWN) {
            let label = match &entry.application {
                Some(application) => widget::column::with_capacity(2)
                    .push(widget::text::body(&entry.name))
                    .push(widget::text::caption(application))
                    .into(),
                None => Element::from(widget::text::body(&entry.name)),
            };

            list = list.add(
                widget::row::with_capacity(2)
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .push(widget::icon(entry.icon.as_cosmic_icon()).size(24))
                    .push(label)
                    .apply(widget::button::custom)
                    .class(cosmic::theme::Button::MenuItem)
                    .padding([8, 16])
                    .width(Length::Fill)
                    .on_press(Message::CatalogPick(*index)),
            );
        }

        let hint = if matched.is_empty() {
            Some(widget::text::caption(fl!("shortcut-catalog", "none")))
        } else if matched.len() > CATALOG_SHOWN {
            let hidden: usize = matched.len() - CATALOG_SHOWN;
            Some(widget::text::caption(fl!(
                "shortcut-catalog",
                "more",
                count = hidden
            )))
        } else {
            None
        };

        let mut column = widget::column::with_capacity(4)
            .spacing(4)
            .push(widget::text::body(fl!("shortcut-catalog")))
            .push(
                widget::search_input(fl!("shortcut-catalog", "search"), &self.add_shortcut.search)
                    .on_input(Message::CatalogSearch)
                    .on_clear(Message::CatalogSearch(String::new())),
            );

        if !matched.is_empty() {
            column = column.push(list);
        }
        if let Some(hint) = hint {
            column = column.push(hint);
        }

        column.into()
    }

    fn add_keybinding_context(&self) -> Element<'_, Message> {
        let name_input = widget::text_input("", &self.add_shortcut.name)
            .padding([6, 12])
            .on_input(Message::NameInput)
            .on_submit(|_| Message::NameSubmit)
            .id(self.name_id.clone());

        let task_input = widget::text_input("", &self.add_shortcut.task)
            .padding([6, 12])
            .on_input(Message::TaskInput)
            .on_submit(|_| Message::EditCombination)
            .id(self.task_id.clone());

        let name_control = widget::column::with_capacity(2)
            .spacing(4)
            .push(widget::text::body(fl!("shortcut-name")))
            .push(name_input);

        let command_control = widget::column::with_capacity(2)
            .spacing(4)
            .push(widget::text::body(fl!("command")))
            .push(task_input);

        let input_fields = widget::column::with_capacity(3)
            .spacing(12)
            .push(self.catalog_picker())
            .push(name_control)
            .push(command_control)
            .padding([16, 24]);

        let keys = self.add_shortcut.keys.iter().fold(
            widget::list_column(),
            |column, (id, (text, widget_id))| {
                let key_combination = widget::editable_input(
                    fl!("type-key-combination"),
                    // WMDE: in words; what is typed here is ignored, so they never come back.
                    super::keys::label_of_input(text),
                    self.add_shortcut.editing == Some(id),
                    move |enable| Message::KeyEditing(id, enable),
                )
                .on_focus(Message::KeyEditing(id, true))
                .select_on_focus(true)
                .on_input(move |input| Message::KeyInput(id, input))
                .on_submit(|_| Message::AddKeybinding)
                .on_tab(Message::TabPressed) // capture Tab to prevent focus navigation
                .padding([0, 12])
                .id(widget_id.clone())
                .apply(widget::container)
                .padding([8, 24]);

                column.add(key_combination)
            },
        );

        let controls = widget::list_column().add(input_fields).add(keys);

        let add_keybinding_button = widget::button::standard(fl!("add-another-keybinding"))
            .on_press(Message::AddShortcut)
            .apply(widget::container)
            .width(Length::Fill)
            .align_x(Alignment::End);

        widget::column::with_capacity(2)
            .spacing(32)
            .push(controls)
            .push(add_keybinding_button)
            .into()
    }

    fn add_shortcut(&mut self, mut binding: Binding, replace: bool) {
        if replace {
            self.model.config_remove(&binding);
        } else if let Some(action) = self.model.config_contains(&binding) {
            let shortcuts = self.model.shortcuts_system_config();
            let action_str = super::action_name(&action, &shortcuts);
            self.replace_dialog.push((binding, action, action_str));
            return;
        }
        binding.keycode = None;
        binding.description = Some(self.add_shortcut.name.clone());
        let new_action = Action::Spawn(self.add_shortcut.task.clone());
        self.model.config_add(new_action, binding);
        self.refresh_stock();
    }

    /// WMDE: looks again at what has become of the system's own custom shortcuts. Returns
    /// whether a key of theirs that was taken is free, which brings its shortcut back.
    fn refresh_stock(&mut self) -> bool {
        self.stock_disabled = !self.disabled_stock().is_empty();
        let taken = self.taken_stock();
        let before = std::mem::replace(&mut self.stock_taken, taken);
        before
            .iter()
            .any(|(key, _)| !self.stock_taken.iter().any(|(taken, _)| taken == key))
    }

    /// WMDE: reads the list anew and leaves the open shortcut open.
    fn reload_rows(&mut self) {
        let open = self
            .model
            .shortcut_context
            .and_then(|id| self.model.shortcut_models.get(id))
            .map(|model| model.action.clone());
        _ = self.model.on_enter();
        self.model.shortcut_context = open.and_then(|action| {
            let mut models = self.model.shortcut_models.iter();
            models
                .find(|(_, model)| model.action == action)
                .map(|(id, _)| id)
        });
    }

    /// WMDE: the keys of the system's own custom shortcuts that another action has, and what
    /// those shortcuts are called.
    fn taken_stock(&self) -> Vec<(Binding, String)> {
        let shortcuts = self.model.shortcuts_system_config();
        let defaults = self.model.defaults.0.iter();
        let mut taken: Vec<_> = defaults
            .filter(|(binding, action)| {
                matches!(action, Action::Spawn(_))
                    && shortcuts
                        .0
                        .get(binding)
                        .is_some_and(|now| now != *action && *now != Action::Disable)
            })
            .map(|(binding, action)| (binding.clone(), super::action_name(action, &shortcuts)))
            .collect();
        taken.sort_by_cached_key(|(binding, name)| (name.to_lowercase(), binding.to_string()));
        taken
    }

    /// WMDE: the keys of the system's own custom shortcuts that the user has disabled. A key
    /// taken by another shortcut is not one of them.
    fn disabled_stock(&self) -> Vec<Binding> {
        let custom = self.model.shortcuts_config();
        let defaults = self.model.defaults.0.iter();
        defaults
            .filter(|(binding, action)| {
                matches!(action, Action::Spawn(_))
                    && custom.0.get(binding) == Some(&Action::Disable)
            })
            .map(|(binding, _)| binding.clone())
            .collect()
    }
}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
        self.model.entity = entity;
    }

    fn info(&self) -> page::Info {
        page::Info::new("custom-shortcuts", "input-keyboard-symbolic")
            .title(fl!("custom-shortcuts"))
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![sections.insert(shortcuts())])
    }

    // WMDE: Escape and closing the dialog window cancel the dialog, as its cancel button does.
    fn dialog_cancel(&self) -> Option<crate::pages::Message> {
        if !self.replace_dialog.is_empty() {
            return Some(crate::pages::Message::CustomShortcuts(
                Message::ReplaceCancel,
            ));
        }
        self.model
            .dialog_cancel()
            .map(|m| crate::pages::Message::CustomShortcuts(Message::Shortcut(m)))
    }

    fn dialog(&self) -> Option<Element<'_, crate::pages::Message>> {
        // Check if a new shortcut is being added that requires a replace dialog.
        if let Some((binding, _action, action_str)) = self.replace_dialog.last() {
            let primary_action = button::suggested(fl!("replace")).on_press(Message::ReplaceApply);

            let secondary_action = button::standard(fl!("cancel")).on_press(Message::ReplaceCancel);

            let dialog = widget::dialog()
                .title(fl!("replace-shortcut-dialog"))
                .icon(icon::from_name("dialog-warning").size(64))
                .body(fl!(
                    "replace-shortcut-dialog",
                    "desc",
                    shortcut = super::keys::label(binding),
                    name = action_str.clone()
                ))
                .primary_action(primary_action)
                .secondary_action(secondary_action)
                .apply(Element::from)
                .map(crate::pages::Message::CustomShortcuts);

            return Some(dialog);
        }

        // Check if a keybinding is being added that requires a replace dialog.
        self.model
            .dialog()
            .map(|el| el.map(|m| crate::pages::Message::CustomShortcuts(Message::Shortcut(m))))
    }

    fn context_drawer(&self) -> Option<ContextDrawer<'_, crate::pages::Message>> {
        if self.add_shortcut.active {
            Some(
                cosmic::app::context_drawer(
                    self.add_keybinding_context()
                        .map(crate::pages::Message::CustomShortcuts),
                    crate::pages::Message::CloseContextDrawer,
                )
                .title(fl!("custom-shortcuts", "context")),
            )
        } else {
            self.model.context_drawer(|msg| {
                crate::pages::Message::CustomShortcuts(Message::Shortcut(msg))
            })
        }
    }

    fn on_context_drawer_close(&mut self) -> Task<crate::pages::Message> {
        self.model.on_context_drawer_close()
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        self.add_shortcut = Default::default();
        _ = self.model.on_enter();
        self.refresh_stock();
        Task::none()
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        self.model.on_clear();
        catalog::forget_names();
        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard()
    }

    #[cfg(feature = "wayland")]
    fn subscription(
        &self,
        core: &cosmic::Core,
    ) -> cosmic::iced::Subscription<crate::pages::Message> {
        use cosmic::iced::event::listen_with;
        use cosmic::iced::{self};

        cosmic::iced::Subscription::batch(vec![
            if self.add_shortcut.active
                && self.add_shortcut.editing.is_some()
                && self.replace_dialog.is_empty()
            {
                listen_with(|event, _, _| match event {
                    iced::event::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                        key,
                        physical_key,
                        location,
                        modifiers,
                        ..
                    }) => {
                        use cosmic::iced::keyboard::Key;
                        use cosmic::iced::keyboard::key::Named;
                        if matches!(
                            key,
                            Key::Named(Named::Super | Named::Alt | Named::Control | Named::Shift)
                        ) {
                            return None;
                        }
                        super::keys::scancode(physical_key).map(|code| {
                            crate::pages::Message::CustomShortcuts(Message::KeyPressed(
                                code, key, location, modifiers,
                            ))
                        })
                    }
                    iced::event::Event::Keyboard(iced::keyboard::Event::KeyReleased {
                        key,
                        physical_key,
                        location,
                        ..
                    }) => {
                        use cosmic::iced::keyboard::Key;
                        use cosmic::iced::keyboard::key::Named;
                        if matches!(
                            key,
                            Key::Named(Named::Super | Named::Alt | Named::Control | Named::Shift)
                        ) {
                            return None;
                        }
                        super::keys::scancode(physical_key).map(|code| {
                            crate::pages::Message::CustomShortcuts(Message::KeyReleased(
                                code, key, location,
                            ))
                        })
                    }
                    iced::event::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(e)) => {
                        Some(crate::pages::Message::CustomShortcuts(
                            Message::ModifiersChanged(e),
                        ))
                    }

                    _ => None,
                })
            } else {
                cosmic::iced::Subscription::none()
            },
            self.model
                .subscription(core)
                .map(|m| crate::pages::Message::CustomShortcuts(Message::Shortcut(m))),
        ])
    }
}

impl page::AutoBind<crate::pages::Message> for Page {}

// WMDE: a stock shortcut is marked as one, so that removing it writes `Disable`: without an entry
// of its own the stock one would be back. The rows go by name, as the order of a map is random.
fn bindings(defaults: &Shortcuts, keybindings: &Shortcuts) -> Slab<ShortcutModel> {
    let actions: BTreeSet<&Action> = keybindings
        .0
        .values()
        .filter(|action| matches!(action, Action::Spawn(_)))
        .collect();

    let mut models: Vec<_> = actions
        .into_iter()
        .map(|action| {
            let mut model = ShortcutModel::new(defaults, keybindings, action.clone());
            model.modified = 0;
            model
        })
        .collect();
    models.sort_by_cached_key(|model| model.description.to_lowercase());

    models.into_iter().enumerate().collect()
}

fn shortcuts() -> Section<crate::pages::Message> {
    let descriptions = Slab::new();

    // TODO: Add shortcuts to descriptions

    Section::default()
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, _section| {
            let content = if page.model.shortcut_models.is_empty() {
                widget::settings::section()
                    .add(widget::settings::item_row(vec![
                        widget::text::body(fl!("custom-shortcuts", "none")).into(),
                    ]))
                    .into()
            } else {
                page.model.view().map(Message::Shortcut)
            };

            // WMDE: the restore button leaves the user's own shortcuts as they are, so this says
            // what it does not bring back and which key to free for it.
            let taken = (!page.stock_taken.is_empty()).then(|| {
                let list: Vec<_> = page
                    .stock_taken
                    .iter()
                    .map(|(key, name)| format!("{name} ({})", super::keys::label(key)))
                    .collect();
                widget::text::caption(fl!(
                    "stock-shortcuts-taken",
                    count = list.len(),
                    list = list.join(", ")
                ))
            });

            let restore_stock = page.stock_disabled.then(|| {
                widget::button::standard(fl!("stock-shortcuts-restore"))
                    .on_press(Message::RestoreStock)
            });

            let add_shortcut = widget::button::standard(fl!("custom-shortcuts", "add"))
                .on_press(Message::ShortcutContext);

            let buttons = widget::row::with_capacity(2)
                .push_maybe(restore_stock)
                .push(add_shortcut)
                .spacing(cosmic::theme::spacing().space_xs)
                .apply(widget::container)
                .width(Length::Fill)
                .align_x(Alignment::End);

            let content = widget::column::with_capacity(2)
                .push(content)
                .push_maybe(taken)
                .spacing(cosmic::theme::spacing().space_xxs);

            widget::column::with_capacity(2)
                .push(content)
                .push(buttons)
                .spacing(24)
                .apply(Element::from)
                .map(crate::pages::Message::CustomShortcuts)
        })
}

#[cfg(test)]
mod tests {
    use super::super::ShortcutBinding;
    use super::super::common::Model;
    use super::*;
    use cosmic::cosmic_config::ConfigSet;
    use cosmic_comp_config::workspace::WorkspaceLayout;

    fn page() -> Page {
        page_at("wmde-settings-custom-shortcuts-test")
    }

    /// A page whose config is not the user's.
    fn page_at(dir: &str) -> Page {
        catalog::set_names(&[]);
        let dir = std::env::temp_dir().join(format!("{dir}-{}", std::process::id()));
        Page {
            entity: page::Entity::null(),
            model: Model {
                entity: page::Entity::null(),
                add_keybindings_button_id: widget::Id::unique(),
                defaults: Shortcuts::default(),
                editing: None,
                replace_dialog: None,
                shortcut_models: Slab::new(),
                shortcut_context: None,
                shortcut_title: String::new(),
                config: cosmic::cosmic_config::Config::with_custom_path("shortcuts", 1, dir)
                    .unwrap(),
                custom: true,
                workspace_layout: Default::default(),
                actions: bindings,
            },
            add_shortcut: AddShortcut::default(),
            replace_dialog: Vec::new(),
            stock_disabled: false,
            stock_taken: Vec::new(),
            task_id: widget::Id::unique(),
            name_id: widget::Id::unique(),
        }
    }

    fn press(page: &mut Page, keycode: u32, key: Named, modifiers: Modifiers) {
        let location = Location::Standard;
        _ = page.update(Message::KeyPressed(
            keycode,
            Key::Named(key),
            location,
            modifiers,
        ));
        _ = page.update(Message::KeyReleased(keycode, Key::Named(key), location));
    }

    /// Without a name and a command, so that nothing is saved.
    fn page_with_super_f10() -> Page {
        let mut page = page();
        page.add_shortcut.enable();
        _ = page.update(Message::KeyEditing(0, true));
        _ = page.update(Message::ModifiersChanged(Modifiers::LOGO));
        press(&mut page, 68, Named::F10, Modifiers::LOGO);
        _ = page.update(Message::KeyEditing(0, false));
        page
    }

    #[test]
    fn keys_released_after_the_edit_are_ignored() {
        let mut page = page_with_super_f10();
        _ = page.update(Message::ModifiersChanged(Modifiers::empty()));
        press(&mut page, 63, Named::F5, Modifiers::empty());
        assert_eq!(page.add_shortcut.keys[0].0, "Super+F10");
    }

    #[test]
    fn an_edit_starts_without_the_last_modifiers() {
        let mut page = page_with_super_f10();
        _ = page.update(Message::KeyEditing(0, true));
        press(&mut page, 63, Named::F5, Modifiers::empty());
        assert_eq!(page.add_shortcut.keys[0].0, "F5");
    }
    /// The microphone key: iced has no name for it.
    const MIC_MUTE: u32 = 190;

    #[test]
    fn a_media_key_is_saved_by_its_keysym() {
        let mut page = page_at("wmde-settings-custom-shortcuts-media-test");
        page.add_shortcut.enable();
        _ = page.update(Message::KeyEditing(0, true));
        let (key, location) = (Key::Unidentified, Location::Standard);
        let no_modifiers = Modifiers::empty();
        _ = page.update(Message::KeyPressed(
            MIC_MUTE,
            key.clone(),
            location,
            no_modifiers,
        ));
        assert_eq!(page.add_shortcut.keys[0].0, "XF86AudioMicMute");

        page.add_shortcut.name = "Name".into();
        page.add_shortcut.task = "command".into();
        _ = page.update(Message::KeyReleased(MIC_MUTE, key, location));

        let saved = page.model.shortcuts_system_config();
        let action = Action::Spawn("command".into());
        let bindings: Vec<_> = saved.shortcuts(&action).map(|b| b.key).collect();
        assert_eq!(bindings, [Some(xkeysym::Keysym::XF86_AudioMicMute)]);
    }

    #[test]
    fn a_media_key_is_assigned_to_an_action() {
        let mut model = page_at("wmde-settings-action-shortcuts-media-test").model;
        let action = Action::Close;
        let none = Shortcuts::default();
        let mut shortcut = ShortcutModel::new(&none, &none, action.clone());
        let id = shortcut.bindings.insert(ShortcutBinding {
            id: widget::Id::unique(),
            binding: Binding::default(),
            pending: Binding::default(),
            input: String::new(),
            is_default: false,
            is_saved: false,
        });
        model.shortcut_context = Some(model.shortcut_models.insert(shortcut));
        model.editing = Some(id);

        let (key, location) = (Key::Unidentified, Location::Standard);
        let no_modifiers = Modifiers::empty();
        _ = model.update(ShortcutMessage::KeyPressed(
            MIC_MUTE,
            key.clone(),
            location,
            no_modifiers,
        ));
        _ = model.update(ShortcutMessage::KeyReleased(MIC_MUTE, key, location));

        let saved = model.shortcuts_system_config();
        let bindings: Vec<_> = saved.shortcuts(&action).map(|b| b.key).collect();
        assert_eq!(bindings, [Some(xkeysym::Keysym::XF86_AudioMicMute)]);
    }

    #[test]
    fn a_row_opens_with_the_key_it_shows_first() {
        let mut model = page_at("wmde-settings-workspace-arrows-test").model;
        let action = Action::NextWorkspace;
        let arrows = ["Super+Ctrl+Right", "Super+Ctrl+Down"].map(|key| {
            let binding = Binding::from_str(key).unwrap();
            (binding, action.clone())
        });
        let shortcuts = Shortcuts(arrows.into_iter().collect());
        let shortcut = ShortcutModel::new(&shortcuts, &shortcuts, action);
        let id = model.shortcut_models.insert(shortcut);

        for (layout, key) in [
            (WorkspaceLayout::Vertical, "Super+Ctrl+Down"),
            (WorkspaceLayout::Horizontal, "Super+Ctrl+Right"),
        ] {
            model.workspace_layout = layout;
            _ = model.update(ShortcutMessage::ShowShortcut(id, String::new()));
            let edited = &model.shortcut_models[id].bindings[model.editing.unwrap()];
            assert_eq!(edited.input, key);
        }
    }

    /// A page with the shortcuts of the system and of the user in its config.
    fn page_with(dir: &str, defaults: &[(&str, &str)], custom: &[(&str, &str)]) -> Page {
        let shortcuts = |list: &[(&str, &str)]| {
            Shortcuts(
                list.iter()
                    .map(|(keys, command)| {
                        let binding = Binding::from_str(keys).unwrap();
                        (binding, Action::Spawn((*command).to_owned()))
                    })
                    .collect(),
            )
        };
        let mut page = page_at(dir);
        let config = &page.model.config;
        config.set("defaults", shortcuts(defaults)).unwrap();
        config.set("custom", shortcuts(custom)).unwrap();
        _ = page.model.on_enter();
        page
    }

    fn rows(page: &Page) -> Vec<&str> {
        let models = page.model.shortcut_models.iter();
        models.map(|(_, model)| &*model.description).collect()
    }

    fn delete(page: &mut Page, name: &str) {
        let mut models = page.model.shortcut_models.iter();
        let (id, _) = models.find(|(_, m)| m.description == name).unwrap();
        _ = page.update(Message::Shortcut(ShortcutMessage::DeleteShortcut(id)));
        _ = page.model.on_enter();
    }

    #[test]
    fn a_removed_stock_shortcut_is_disabled() {
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-remove-test",
            &[("Print", "screenshot"), ("XF86Calculator", "calculator")],
            &[("Super+F9", "own")],
        );
        assert_eq!(rows(&page), ["calculator", "own", "screenshot"]);

        delete(&mut page, "calculator");
        assert_eq!(rows(&page), ["own", "screenshot"]);
        let key = Binding::from_str("XF86Calculator").unwrap();
        let custom = page.model.shortcuts_config();
        assert_eq!(custom.0.get(&key), Some(&Action::Disable));

        // There is nothing to disable under the user's own one.
        delete(&mut page, "own");
        assert_eq!(rows(&page), ["screenshot"]);
        assert_eq!(page.model.shortcuts_config().0.len(), 1);
    }

    #[test]
    fn rows_keep_their_order_and_names() {
        let commands: Vec<_> = (b'a'..=b'z').map(|c| char::from(c).to_string()).collect();
        let keys: Vec<_> = commands.iter().map(|c| format!("Super+{c}")).collect();
        let list: Vec<_> = keys
            .iter()
            .zip(&commands)
            .map(|(k, c)| (&**k, &**c))
            .collect();
        let mut page = page_with("wmde-settings-custom-shortcuts-order-test", &list, &[]);
        assert_eq!(rows(&page), commands);

        // The second key of a named shortcut is saved without the name.
        let mut named = Binding::from_str("Super+F9").unwrap();
        named.description = Some("Name".into());
        let action = Action::Spawn("command".into());
        page.model.config_add(action.clone(), named);
        let unnamed = Binding::from_str("F9").unwrap();
        page.model.config_add(action, unnamed);
        for _ in 0..20 {
            _ = page.model.on_enter();
            assert_eq!(rows(&page)[14], "Name");
            assert_eq!(rows(&page).len(), 27);
        }
    }

    fn custom(page: &Page, keys: &str) -> Option<Action> {
        let binding = Binding::from_str(keys).unwrap();
        page.model.shortcuts_config().0.get(&binding).cloned()
    }

    #[test]
    fn disabled_stock_shortcuts_can_be_brought_back() {
        let own = Some(Action::Spawn("own".into()));
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-restore-test",
            &[("Print", "screenshot"), ("XF86Calculator", "calculator")],
            &[("Print", "own"), ("Super+F9", "other")],
        );
        let click = |page: &mut Page, name| {
            let mut models = page.model.shortcut_models.iter();
            let (id, _) = models.find(|(_, m)| m.description == name).unwrap();
            _ = page.update(Message::Shortcut(ShortcutMessage::DeleteShortcut(id)));
        };
        assert!(!page.stock_disabled);
        click(&mut page, "calculator");
        assert!(page.stock_disabled);

        _ = page.update(Message::RestoreStock);
        assert!(!page.stock_disabled);
        assert_eq!(rows(&page), ["calculator", "other", "own"]);
        assert_eq!(custom(&page, "XF86Calculator"), None);
        // The user's own shortcut keeps the stock key it has taken.
        assert_eq!(custom(&page, "Print"), own);

        // Removing one of the user's own is nothing to bring back.
        click(&mut page, "other");
        assert!(!page.stock_disabled);
    }

    const PRINT: (u32, Named) = (99, Named::PrintScreen);
    const F7: (u32, Named) = (65, Named::F7);
    const F8: (u32, Named) = (66, Named::F8);
    const F9: (u32, Named) = (67, Named::F9);

    /// Opens a shortcut and presses another key for it.
    fn change(page: &mut Page, name: &str, (keycode, key): (u32, Named)) {
        let mut models = page.model.shortcut_models.iter();
        let (id, _) = models.find(|(_, m)| m.description == name).unwrap();
        let (key, location) = (Key::Named(key), Location::Standard);
        for message in [
            ShortcutMessage::ShowShortcut(id, name.to_owned()),
            ShortcutMessage::KeyPressed(keycode, key.clone(), location, Modifiers::empty()),
            ShortcutMessage::KeyReleased(keycode, key, location),
        ] {
            _ = page.update(Message::Shortcut(message));
        }
    }

    #[test]
    fn a_stock_key_replaced_by_a_taken_one_is_disabled() {
        let screenshot = Some(Action::Spawn("screenshot".into()));
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-replace-test",
            &[("Print", "screenshot")],
            &[("F9", "own")],
        );
        change(&mut page, "screenshot", F9);
        assert_eq!(custom(&page, "Print"), None);
        _ = page.update(Message::Shortcut(ShortcutMessage::ApplyReplace));
        assert_eq!(custom(&page, "Print"), Some(Action::Disable));
        assert_eq!(custom(&page, "F9"), screenshot);
        assert_eq!(rows(&page), ["screenshot"]);

        // The key it has now is not a stock one.
        change(&mut page, "screenshot", F8);
        assert_eq!(custom(&page, "F9"), None);
        assert_eq!(custom(&page, "F8"), screenshot);
    }

    #[test]
    fn a_stock_key_can_be_changed_and_changed_back() {
        let screenshot = Some(Action::Spawn("screenshot".into()));
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-change-test",
            &[("Print", "screenshot")],
            &[],
        );
        change(&mut page, "screenshot", F8);
        change(&mut page, "screenshot", F7);
        assert_eq!(custom(&page, "Print"), Some(Action::Disable));
        assert_eq!(custom(&page, "F8"), None);
        assert_eq!(custom(&page, "F7"), screenshot);

        change(&mut page, "screenshot", PRINT);
        assert_eq!(custom(&page, "Print"), screenshot);
        assert_eq!(custom(&page, "F7"), None);
        assert!(!page.stock_disabled);

        change(&mut page, "screenshot", F7);
        assert_eq!(custom(&page, "Print"), Some(Action::Disable));
    }

    /// The stock shortcuts whose keys are taken, as `name (key)`.
    fn taken(page: &Page) -> Vec<String> {
        let taken = page.stock_taken.iter();
        taken
            .map(|(key, name)| format!("{name} ({})", key.to_string()))
            .collect()
    }

    fn page_with_taken_keys(dir: &str) -> Page {
        let mut page = page_with(
            dir,
            &[
                ("Print", "screenshot"),
                ("Shift+Print", "screenshot window"),
                ("Ctrl+Print", "screenshot full"),
                ("XF86Calculator", "calculator"),
            ],
            &[("Print", "own"), ("Shift+Print", "other")],
        );
        catalog::set_names(&[("screenshot", "Take a picture")]);
        _ = page::Page::on_enter(&mut page);
        page
    }

    #[test]
    fn a_stock_shortcut_whose_key_is_taken_is_named_until_the_key_is_free() {
        let mut page = page_with_taken_keys("wmde-settings-custom-shortcuts-taken-test");
        // The command stands in for a name nothing declares.
        assert_eq!(
            taken(&page),
            ["screenshot window (Shift+Print)", "Take a picture (Print)"]
        );
        assert_eq!(
            rows(&page),
            ["calculator", "other", "own", "screenshot full"]
        );

        // Neither a disabled one nor the restore button is about these keys.
        let click = |page: &mut Page, name| {
            let mut models = page.model.shortcut_models.iter();
            let (id, _) = models.find(|(_, m)| m.description == name).unwrap();
            _ = page.update(Message::Shortcut(ShortcutMessage::DeleteShortcut(id)));
        };
        click(&mut page, "calculator");
        assert_eq!(taken(&page).len(), 2);
        _ = page.update(Message::RestoreStock);
        assert_eq!(taken(&page).len(), 2);

        // The shortcut is back in the list as soon as its key is free.
        click(&mut page, "own");
        assert_eq!(taken(&page), ["screenshot window (Shift+Print)"]);
        assert_eq!(
            rows(&page),
            ["calculator", "other", "screenshot full", "Take a picture"]
        );
    }

    #[test]
    fn a_shortcut_that_frees_a_stock_key_stays_open() {
        let mut page = page_with_taken_keys("wmde-settings-custom-shortcuts-free-test");
        change(&mut page, "own", F9);
        assert_eq!(taken(&page), ["screenshot window (Shift+Print)"]);
        assert!(rows(&page).contains(&"Take a picture"));
        let open = page.model.shortcut_context.unwrap();
        let own = Action::Spawn("own".into());
        assert_eq!(page.model.shortcut_models[open].action, own);
        assert_eq!(custom(&page, "F9"), Some(own));

        // It takes the key again.
        change(&mut page, "own", PRINT);
        _ = page.update(Message::Shortcut(ShortcutMessage::ApplyReplace));
        assert_eq!(taken(&page).len(), 2);
        assert!(!rows(&page).contains(&"Take a picture"));
    }

    /// A page with a shortcut the user has called `Mine`, on F9.
    fn page_with_a_named_one(dir: &str) -> Page {
        let mut page = page_with(dir, &[("Print", "screenshot"), ("F8", "calculator")], &[]);
        catalog::set_names(&[("screenshot", "Screenshot"), ("own", "Application")]);
        page.add_shortcut.name = "Mine".into();
        page.add_shortcut.task = "own".into();
        page.add_shortcut(Binding::from_str("F9").unwrap(), false);
        _ = page::Page::on_enter(&mut page);
        assert_eq!(rows(&page), ["calculator", "Mine", "Screenshot"]);
        page
    }

    fn asked_about(page: &Page) -> &str {
        let (.., name) = page.model.replace_dialog.as_ref().unwrap();
        name
    }

    #[test]
    fn a_name_of_a_command_is_only_shown() {
        let mut page = page_with_a_named_one("wmde-settings-custom-shortcuts-names-test");
        change(&mut page, "Screenshot", F7);
        let screenshot = Action::Spawn("screenshot".into());
        assert_eq!(custom(&page, "F7"), Some(screenshot.clone()));
        let saved = page.model.shortcuts_config();
        assert!(
            saved
                .shortcuts(&screenshot)
                .all(|b| b.description.is_none())
        );
    }

    #[test]
    fn the_question_names_the_shortcut_that_has_the_key() {
        let mut page = page_with_a_named_one("wmde-settings-custom-shortcuts-question-test");
        change(&mut page, "Mine", PRINT);
        assert_eq!(asked_about(&page), "Screenshot");
        _ = page.update(Message::Shortcut(ShortcutMessage::CancelReplace));
        change(&mut page, "Screenshot", F9);
        assert_eq!(asked_about(&page), "Mine");
        _ = page.update(Message::Shortcut(ShortcutMessage::CancelReplace));

        page.add_shortcut(Binding::from_str("F9").unwrap(), false);
        page.add_shortcut(Binding::from_str("Print").unwrap(), false);
        let asked = page.replace_dialog.iter().map(|(.., name)| &**name);
        assert_eq!(asked.collect::<Vec<_>>(), ["Mine", "Screenshot"]);
    }

    #[test]
    fn a_shortcut_keeps_the_name_the_user_has_given_it() {
        let mut page = page_with_a_named_one("wmde-settings-custom-shortcuts-own-name-test");
        // On a free key, on a taken one, and on a disabled one of the system.
        change(&mut page, "Mine", F7);
        _ = page::Page::on_enter(&mut page);
        assert_eq!(rows(&page), ["calculator", "Mine", "Screenshot"]);

        change(&mut page, "Mine", PRINT);
        _ = page.update(Message::Shortcut(ShortcutMessage::ApplyReplace));
        _ = page::Page::on_enter(&mut page);
        assert_eq!(rows(&page), ["calculator", "Mine"]);
        assert_eq!(taken(&page), ["Screenshot (Print)"]);

        delete(&mut page, "calculator");
        change(&mut page, "Mine", F8);
        _ = page::Page::on_enter(&mut page);
        assert_eq!(rows(&page), ["Mine", "Screenshot"]);
    }

    #[test]
    fn a_second_key_has_the_name_too() {
        let mut page = page_with_a_named_one("wmde-settings-custom-shortcuts-second-key-test");
        let mut models = page.model.shortcut_models.iter();
        let (id, _) = models.find(|(_, m)| m.description == "Mine").unwrap();
        let (key, location) = (Key::Named(F7.1), Location::Standard);
        for message in [
            ShortcutMessage::ShowShortcut(id, "Mine".to_owned()),
            ShortcutMessage::AddAnotherKeybinding,
            ShortcutMessage::KeyPressed(F7.0, key.clone(), location, Modifiers::empty()),
            ShortcutMessage::KeyReleased(F7.0, key, location),
        ] {
            _ = page.update(Message::Shortcut(message));
        }
        page.model.config_remove(&Binding::from_str("F9").unwrap());
        _ = page::Page::on_enter(&mut page);
        assert_eq!(rows(&page), ["calculator", "Mine", "Screenshot"]);
    }

    #[test]
    fn the_open_shortcut_can_be_removed() {
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-drawer-test",
            &[("Print", "screenshot")],
            &[],
        );
        let (id, _) = page.model.shortcut_models.iter().next().unwrap();
        _ = page.update(Message::Shortcut(ShortcutMessage::ShowShortcut(
            id,
            String::new(),
        )));
        _ = page.update(Message::Shortcut(ShortcutMessage::DeleteShortcut(id)));
        assert!(page::Page::context_drawer(&page).is_none());
    }

    /// The last request to capture the keys of the system, or to stop, in a task.
    fn capture<T: 'static>(task: Task<T>) -> Option<bool> {
        use cosmic::iced::runtime::platform_specific::{Action as Platform, wayland};
        use cosmic::iced::runtime::{Action, task::into_stream};
        use futures::StreamExt;

        let requests = into_stream(task)?.filter_map(|action| async move {
            match action {
                Action::PlatformSpecific(Platform::Wayland(wayland::Action::InhibitShortcuts(
                    on,
                ))) => Some(on),
                _ => None,
            }
        });
        futures::executor::block_on(requests.collect::<Vec<_>>())
            .last()
            .copied()
    }

    #[test]
    fn keys_are_captured_while_a_shortcut_is_open_for_editing() {
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-capture-test",
            &[("Print", "screenshot"), ("XF86Calculator", "calculator")],
            &[("F9", "own")],
        );
        let id = |page: &Page, name| {
            let mut models = page.model.shortcut_models.iter();
            models.find(|(_, m)| m.description == name).unwrap().0
        };
        let send = |page: &mut Page, message| capture(page.update(Message::Shortcut(message)));
        let open = |page: &mut Page, name| {
            let message = ShortcutMessage::ShowShortcut(id(page, name), String::new());
            send(page, message)
        };

        assert_eq!(open(&mut page, "own"), Some(true));
        let closed = page::Page::on_context_drawer_close(&mut page);
        assert_eq!(capture(closed), Some(false));

        // The question about a taken key ends the edit, whatever the answer.
        change(&mut page, "own", PRINT);
        assert!(page.model.replace_dialog.is_some() && page.model.editing.is_none());
        _ = send(&mut page, ShortcutMessage::CancelReplace);
        assert!(page.model.editing.is_none());

        // So do the key it already has, and one that cannot be a shortcut.
        change(&mut page, "own", F9);
        assert!(page.model.replace_dialog.is_none() && page.model.editing.is_none());
        change(&mut page, "own", (28, Named::Enter));
        assert!(page.model.editing.is_none());
        assert!(custom(&page, "F9").is_some());

        // Without its only key there is nothing to edit, now and when opened again.
        assert_eq!(open(&mut page, "own"), Some(true));
        let removed = send(&mut page, ShortcutMessage::DeleteBinding(0));
        assert_eq!(removed, Some(false));
        assert_eq!(open(&mut page, "own"), Some(false));

        // These take the panel away.
        assert_eq!(open(&mut page, "calculator"), Some(true));
        let message = ShortcutMessage::DeleteShortcut(id(&page, "calculator"));
        assert_eq!(send(&mut page, message), Some(false));
        assert_eq!(open(&mut page, "screenshot"), Some(true));
        assert_eq!(capture(page.update(Message::RestoreStock)), Some(false));
    }

    #[test]
    fn the_form_for_a_new_shortcut_closes_the_open_one() {
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-form-test",
            &[("Print", "screenshot")],
            &[],
        );
        let (id, _) = page.model.shortcut_models.iter().next().unwrap();
        _ = page.update(Message::Shortcut(ShortcutMessage::ShowShortcut(
            id,
            String::new(),
        )));
        assert!(page.model.editing.is_some());
        _ = page.update(Message::ShortcutContext);
        assert!(page.model.editing.is_none() && page.model.shortcut_context.is_none());
    }

    #[test]
    fn a_new_key_does_not_keep_the_modifiers_of_the_old_one() {
        let screenshot = Some(Action::Spawn("screenshot".into()));
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-modifiers-test",
            &[],
            &[("Ctrl+Shift+Print", "screenshot")],
        );
        change(&mut page, "screenshot", F7);
        assert_eq!(custom(&page, "F7"), screenshot);
        assert_eq!(page.model.shortcuts_config().0.len(), 1);

        // Super alone is a shortcut too, without the old key.
        let (id, _) = page.model.shortcut_models.iter().next().unwrap();
        for message in [
            ShortcutMessage::ShowShortcut(id, String::new()),
            ShortcutMessage::ModifiersChanged(Modifiers::LOGO),
            ShortcutMessage::ModifiersChanged(Modifiers::empty()),
        ] {
            _ = page.update(Message::Shortcut(message));
        }
        assert_eq!(custom(&page, "Super"), screenshot);
        assert_eq!(page.model.shortcuts_config().0.len(), 1);
    }

    #[test]
    fn a_window_closed_with_an_open_shortcut_can_be_drawn() {
        let mut page = page_with(
            "wmde-settings-custom-shortcuts-close-test",
            &[("Print", "screenshot")],
            &[],
        );
        change(&mut page, "screenshot", PRINT);
        assert!(page::Page::context_drawer(&page).is_some());
        _ = page::Page::on_leave(&mut page);
        assert!(page::Page::context_drawer(&page).is_none());
        assert!(page::Page::dialog(&page).is_none());
    }
}
