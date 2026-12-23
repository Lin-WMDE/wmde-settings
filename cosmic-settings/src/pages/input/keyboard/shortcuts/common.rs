// Copyright 2024 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use cosmic::app::ContextDrawer;
use cosmic::iced::event::listen_with;
use cosmic::iced::keyboard::key::Named;
use cosmic::iced::keyboard::{Key, Location, Modifiers};
use cosmic::iced::platform_specific::shell::wayland::commands::keyboard_shortcuts_inhibit;
use cosmic::iced::{self, Alignment, Length};
use cosmic::widget::{self, button, icon, list, settings, text};
use cosmic::{Apply, Element, Task, theme};
use cosmic_comp_config::workspace::{WorkspaceConfig, WorkspaceLayout};
use cosmic_config::{ConfigGet, ConfigSet};
use cosmic_settings_config::shortcuts::action::Direction;
use cosmic_settings_config::shortcuts::{self, Action, Binding, Shortcuts};
use cosmic_settings_page as page;
use slab::Slab;
use slotmap::Key as SlotmapKey;
use std::borrow::Cow;
use std::str::FromStr;
use std::{io, mem};

#[derive(Clone, Debug)]
pub enum ShortcutMessage {
    AddAnotherKeybinding,
    ApplyReplace,
    CancelReplace,
    DeleteBinding(usize),
    DeleteShortcut(usize),
    EditBinding(usize, bool),
    InputBinding(usize, String),
    ResetBindings,
    ShowShortcut(usize, String),
    SubmitBinding(usize),
    TabPressed,
    Inhibited(bool),
    ProtocolUnavailable,
    ModifiersChanged(Modifiers),
    KeyReleased(u32, Key, Location),
    KeyPressed(u32, Key, Location, Modifiers),
}

#[derive(Debug)]
pub struct ShortcutBinding {
    pub id: widget::Id,
    pub binding: Binding,
    pub pending: Binding,
    pub input: String,
    pub is_default: bool,
    pub is_saved: bool,
}

impl ShortcutBinding {
    pub fn reset(&mut self) {
        self.pending = self.binding.clone();
        self.input = self.binding.to_string();
    }
}

#[must_use]
#[derive(Debug)]
pub struct ShortcutModel {
    pub action: Action,
    pub bindings: Slab<ShortcutBinding>,
    pub description: String,
    pub modified: u16,
}

impl ShortcutModel {
    pub fn new(defaults: &Shortcuts, shortcuts: &Shortcuts, action: Action) -> Self {
        let (bindings, modified) =
            shortcuts
                .shortcuts(&action)
                .fold((Slab::new(), 0), |(mut slab, modified), binding| {
                    let is_default = defaults.0.get(binding) == Some(&action);

                    slab.insert(ShortcutBinding {
                        id: widget::Id::unique(),
                        binding: binding.clone(),
                        pending: binding.clone(),
                        input: String::new(),
                        is_default,
                        is_saved: true,
                    });

                    (slab, if is_default { modified } else { modified + 1 })
                });

        Self {
            description: super::action_name(&action, shortcuts),
            modified: defaults.0.iter().filter(|(_, a)| **a == action).fold(
                modified,
                |modified, (binding, _)| {
                    if bindings.iter().any(|(_, model)| model.binding == *binding) {
                        modified
                    } else {
                        modified + 1
                    }
                },
            ),
            action,
            bindings,
        }
    }

    /// WMDE: the name the user has given to the shortcut. Every key of it is saved with the
    /// name, or it would go with the key that has it.
    fn own_name(&self) -> Option<String> {
        self.bindings
            .iter()
            .find_map(|(_, shortcut)| shortcut.binding.description.clone())
    }

    /// WMDE: whether the compositor ignores `binding`: the system binds moving between
    /// workspaces to all four arrows, and the two across `layout` do nothing.
    fn ignores(&self, binding: &Binding, layout: WorkspaceLayout) -> bool {
        let along_workspaces = matches!(
            self.action,
            Action::NextWorkspace
                | Action::PreviousWorkspace
                | Action::MoveToNextWorkspace
                | Action::MoveToPreviousWorkspace
                | Action::SendToNextWorkspace
                | Action::SendToPreviousWorkspace
        );

        along_workspaces
            && binding.inferred_direction().is_some_and(|direction| {
                let layout_of_arrow = match direction {
                    Direction::Left | Direction::Right => WorkspaceLayout::Horizontal,
                    Direction::Up | Direction::Down => WorkspaceLayout::Vertical,
                };
                layout_of_arrow != layout
            })
    }

    /// WMDE: the bindings the row of the action shows: the first three that do something.
    fn shown(&self, layout: WorkspaceLayout) -> impl Iterator<Item = (usize, &ShortcutBinding)> {
        self.bindings
            .iter()
            .filter(move |(_, shortcut)| {
                shortcut.binding.is_set() && !self.ignores(&shortcut.binding, layout)
            })
            .take(3)
    }

    /// WMDE: the binding an opened row edits: the first one it shows.
    fn first_shown(&self, layout: WorkspaceLayout) -> usize {
        self.shown(layout).next().map_or(0, |(id, _)| id)
    }
}

/// WMDE: the shortcuts of the system under those of the user. A map keeps the key it already
/// has, and the name of a shortcut is in its key.
pub(super) fn merged(mut defaults: Shortcuts, custom: Shortcuts) -> Shortcuts {
    for (binding, action) in custom.0 {
        defaults.0.remove(&binding);
        defaults.0.insert(binding, action);
    }
    defaults
}

/// WMDE: the orientation of the workspaces, as the compositor reads it.
pub(super) fn workspace_layout() -> WorkspaceLayout {
    cosmic_config::Config::new(
        crate::config::COSMIC_COMP_CONFIG,
        crate::config::COSMIC_COMP_CONFIG_VERSION,
    )
    .and_then(|config| config.get::<WorkspaceConfig>("workspaces"))
    .unwrap_or_else(|why| {
        if why.is_err() {
            tracing::error!(?why, "failed to read config 'workspaces'");
        }
        WorkspaceConfig::default()
    })
    .workspace_layout
}

#[must_use]
pub struct Model {
    pub entity: page::Entity,
    pub add_keybindings_button_id: cosmic::widget::Id,
    pub defaults: Shortcuts,
    pub editing: Option<usize>,
    pub replace_dialog: Option<(usize, Binding, Action, String)>,
    pub shortcut_models: Slab<ShortcutModel>,
    pub shortcut_context: Option<usize>,
    pub shortcut_title: String,
    pub config: cosmic_config::Config,
    pub custom: bool,
    pub workspace_layout: WorkspaceLayout,
    pub actions: fn(&Shortcuts, &Shortcuts) -> Slab<ShortcutModel>,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            entity: page::Entity::null(),
            add_keybindings_button_id: widget::Id::unique(),
            defaults: Shortcuts::default(),
            editing: None,
            replace_dialog: None,
            shortcut_models: Slab::new(),
            shortcut_context: None,
            shortcut_title: String::new(),
            config: shortcuts::context().unwrap(),
            custom: false,
            workspace_layout: WorkspaceLayout::default(),
            actions: |_, _| Slab::new(),
        }
    }
}

impl Model {
    pub fn actions(mut self, actions: fn(&Shortcuts, &Shortcuts) -> Slab<ShortcutModel>) -> Self {
        self.actions = actions;
        self
    }

    pub fn custom(mut self) -> Self {
        self.custom = true;
        self
    }

    /// Adds a new binding to the shortcuts config
    pub(super) fn config_add(&self, action: Action, binding: Binding) {
        let mut shortcuts = self.shortcuts_config();
        // WMDE: the map would keep the key without the name that comes with the new one.
        shortcuts.0.remove(&binding);
        shortcuts.0.insert(binding, action);

        self.shortcuts_config_set(shortcuts);
    }

    /// Check if a binding is already set
    pub(super) fn config_contains(&self, binding: &Binding) -> Option<Action> {
        self.shortcuts_system_config()
            .0
            .get(binding)
            .cloned()
            .filter(|action| *action != Action::Disable)
    }

    /// Removes a binding from the shortcuts config
    pub(super) fn config_remove(&self, binding: &Binding) {
        let mut shortcuts = self.shortcuts_config();
        shortcuts.0.retain(|b, _| b != binding);
        self.shortcuts_config_set(shortcuts);
    }

    pub(super) fn context_drawer(
        &self,
        apply: fn(ShortcutMessage) -> crate::pages::Message,
    ) -> Option<ContextDrawer<'_, crate::pages::Message>> {
        self.shortcut_context.as_ref().map(|id| {
            cosmic::app::context_drawer(
                context_drawer(
                    &self.shortcut_title,
                    &self.shortcut_models,
                    self.editing,
                    self.add_keybindings_button_id.clone(),
                    *id,
                    self.custom,
                    self.workspace_layout,
                )
                .map(apply),
                crate::pages::Message::CloseContextDrawer,
            )
        })
    }

    /// WMDE: the message of the replace dialog's cancel button, while that dialog is open.
    pub(super) fn dialog_cancel(&self) -> Option<ShortcutMessage> {
        self.replace_dialog
            .is_some()
            .then_some(ShortcutMessage::CancelReplace)
    }

    pub(super) fn dialog(&self) -> Option<Element<'_, ShortcutMessage>> {
        if let Some(&(id, _, _, ref name)) = self.replace_dialog.as_ref()
            && let Some(short_id) = self.shortcut_context
            && let Some(model) = self.shortcut_models.get(short_id)
            && let Some(shortcut) = model.bindings.get(id)
        {
            let primary_action =
                button::suggested(fl!("replace")).on_press(ShortcutMessage::ApplyReplace);

            let secondary_action =
                button::standard(fl!("cancel")).on_press(ShortcutMessage::CancelReplace);

            let dialog = widget::dialog()
                .title(fl!("replace-shortcut-dialog"))
                .icon(icon::from_name("dialog-warning").size(64))
                .body(fl!(
                    "replace-shortcut-dialog",
                    "desc",
                    shortcut = super::keys::label_of_input(&shortcut.input),
                    // WMDE: of the shortcut that has the key, not of the one being edited.
                    name = name.clone()
                ))
                .primary_action(primary_action)
                .secondary_action(secondary_action);

            return Some(dialog.into());
        }

        None
    }

    pub(super) fn on_enter(&mut self) -> cosmic::Task<ShortcutMessage> {
        self.defaults = self.config.get::<Shortcuts>("defaults").unwrap_or_default();
        let shortcuts = self.shortcuts_system_config();

        self.shortcut_models = (self.actions)(&self.defaults, &shortcuts);
        for (_, model) in &mut self.shortcut_models {
            for (_, binding) in &mut model.bindings {
                binding.reset();
            }
        }
        self.shortcut_context = None;
        self.editing = None;
        self.workspace_layout = workspace_layout();

        Task::none()
    }

    // WMDE: the capture of keys starts with the panel, so it has to end with it.
    pub(super) fn on_context_drawer_close<T: Send + 'static>(&mut self) -> Task<T> {
        if let Some(short_id) = self.shortcut_context.take()
            && let Some(model) = self.shortcut_models.get_mut(short_id)
            && let Some(remove_id) = model
                .bindings
                .iter()
                .find(|(_, binding)| !binding.is_saved)
                .map(|(id, _)| id)
        {
            model.bindings.remove(remove_id);
        }

        self.editing = None;

        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard()
    }

    pub(super) fn on_clear(&mut self) {
        self.shortcut_models.clear();
        self.shortcut_models.shrink_to_fit();
        // WMDE: a closing window is drawn once more after this.
        self.shortcut_context = None;
        self.replace_dialog = None;
        self.editing = None;
    }

    /// Gets the custom configuration for keyboard shortcuts.
    pub(super) fn shortcuts_config(&self) -> Shortcuts {
        match self.config.get::<Shortcuts>("custom") {
            Ok(shortcuts) => shortcuts,
            Err(cosmic_config::Error::GetKey(_, why)) if why.kind() == io::ErrorKind::NotFound => {
                Shortcuts::default()
            }
            Err(why) => {
                tracing::error!(?why, "unable to get the current shortcuts config");
                Shortcuts::default()
            }
        }
    }

    /// Gets the system configuration for keyboard shortcuts.
    pub(super) fn shortcuts_system_config(&self) -> Shortcuts {
        merged(
            self.config.get::<Shortcuts>("defaults").unwrap_or_default(),
            self.config.get::<Shortcuts>("custom").unwrap_or_default(),
        )
    }

    /// Writes a new configuration to the keyboard shortcuts config file.
    pub(super) fn shortcuts_config_set(&self, shortcuts: Shortcuts) {
        if let Err(why) = self.config.set("custom", shortcuts) {
            tracing::error!(?why, "failed to write shortcuts config");
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn update(&mut self, message: ShortcutMessage) -> Task<crate::app::Message> {
        match message {
            ShortcutMessage::AddAnotherKeybinding => {
                if let Some(short_id) = self.shortcut_context
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                {
                    // If an empty entry exists, focus it instead of creating a new input.
                    for (binding_id, shortcut) in &mut model.bindings {
                        if shortcut.binding.is_set() || Binding::from_str(&shortcut.input).is_ok() {
                            continue;
                        }

                        self.editing = Some(binding_id);
                        shortcut.reset();

                        return Task::batch(vec![
                            keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard(),
                            widget::text_input::focus(shortcut.id.clone()),
                            widget::text_input::select_all(shortcut.id.clone()),
                        ]);
                    }

                    // Create a new input and focus it.
                    let id = widget::Id::unique();
                    self.editing = Some(model.bindings.insert(ShortcutBinding {
                        id: id.clone(),
                        binding: Binding::default(),
                        pending: Binding::default(),
                        input: String::new(),
                        is_default: false,
                        is_saved: false,
                    }));

                    return Task::batch(vec![
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard(),
                        widget::text_input::focus(id.clone()),
                        widget::text_input::select_all(id),
                    ]);
                }
            }
            ShortcutMessage::ApplyReplace => {
                if let Some((id, mut new_binding, ..)) = self.replace_dialog.take()
                    && let Some(short_id) = self.shortcut_context
                {
                    // Remove conflicting bindings that are saved on disk.
                    self.config_remove(&new_binding);

                    // Clear any binding that matches this in the current model
                    for (_, model) in &mut self.shortcut_models {
                        if let Some(id) = model
                            .bindings
                            .iter()
                            .find(|(_, shortcut)| shortcut.binding == new_binding)
                            .map(|(id, _)| id)
                        {
                            model.bindings.remove(id);
                            break;
                        }
                    }

                    // Update the current model and save the binding to disk.
                    if let Some(model) = self.shortcut_models.get_mut(short_id)
                        && let name = model.own_name()
                        && let Some(shortcut) = model.bindings.get_mut(id)
                    {
                        new_binding.description = name;
                        let prev_binding = shortcut.binding.clone();

                        shortcut.binding = new_binding.clone();
                        shortcut.input.clear();

                        if self.editing == Some(id) {
                            self.editing = None;
                        }

                        let action = model.action.clone();
                        // WMDE: a stock key has no entry to remove, it has to be disabled.
                        if shortcut.is_default {
                            self.config_add(Action::Disable, prev_binding);
                        } else {
                            self.config_remove(&prev_binding);
                        }
                        self.config_add(action, new_binding);
                    }

                    _ = self.on_enter();
                }
            }
            ShortcutMessage::CancelReplace => {
                if let Some(((id, _, _, _), short_id)) =
                    self.replace_dialog.take().zip(self.shortcut_context)
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                    && let Some(binding) = model.bindings.get_mut(id)
                {
                    binding.reset();
                    // WMDE: the edit has ended, so the focus goes where the other ends put it.
                    return cosmic::widget::text_input::focus(
                        self.add_keybindings_button_id.clone(),
                    );
                }
            }
            ShortcutMessage::DeleteBinding(id) => {
                if let Some(short_id) = self.shortcut_context
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                {
                    let shortcut = model.bindings.remove(id);
                    if shortcut.is_default {
                        self.config_add(Action::Disable, shortcut.binding.clone());
                    } else {
                        self.config_remove(&shortcut.binding);
                    }

                    if self.editing == Some(id) {
                        self.editing = None;
                        return keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard();
                    }
                }
            }
            ShortcutMessage::DeleteShortcut(id) => {
                let mut task = Task::none();
                if self.shortcut_context == Some(id) {
                    self.shortcut_context = None;
                    self.editing = None;
                    task = keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard();
                }
                let model = self.shortcut_models.remove(id);
                for (_, shortcut) in model.bindings {
                    if shortcut.is_default {
                        self.config_add(Action::Disable, shortcut.binding);
                    } else {
                        self.config_remove(&shortcut.binding);
                    }
                }
                return task;
            }
            ShortcutMessage::EditBinding(id, enable) => {
                if !enable && self.editing == Some(id) {
                    self.editing = None;
                    if let Some(short_id) = self.shortcut_context
                        && let Some(model) = self.shortcut_models.get_mut(short_id)
                        && let Some(shortcut) = model.bindings.get_mut(id)
                    {
                        shortcut.pending = shortcut.binding.clone();
                        shortcut.input = shortcut.binding.to_string();
                    }
                    return Task::batch(vec![
                        cosmic::widget::text_input::focus(self.add_keybindings_button_id.clone()),
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                    ]);
                }
                if let Some(short_id) = self.shortcut_context
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                    && let Some(shortcut) = model.bindings.get_mut(id)
                {
                    if enable {
                        self.editing = Some(id);
                        shortcut.pending = Binding::default();
                        shortcut.input = shortcut.binding.to_string();
                        return Task::batch(vec![
                            keyboard_shortcuts_inhibit::inhibit_shortcuts(true).discard(),
                            widget::text_input::select_all(shortcut.id.clone()),
                        ]);
                    } else if self.editing == Some(id) {
                        self.editing = None;
                        return keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard();
                    }
                }
            }
            ShortcutMessage::InputBinding(bind_id, ..) => {
                if self.editing.is_none() {
                    return self.update(ShortcutMessage::EditBinding(bind_id, true));
                }
            }
            ShortcutMessage::ResetBindings => {
                if let Some(short_id) = self.shortcut_context {
                    if let Some(model) = self.shortcut_models.get(short_id) {
                        for (_, shortcut) in &model.bindings {
                            self.config_remove(&shortcut.binding);
                        }

                        if let Ok(defaults) = self.config.get::<Shortcuts>("defaults") {
                            for (binding, action) in defaults.0 {
                                if action == model.action {
                                    self.config_remove(&binding);
                                }
                            }
                        }
                    }

                    _ = self.on_enter();
                    return keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard();
                }
            }
            ShortcutMessage::ShowShortcut(id, description) => {
                self.shortcut_context = Some(id);
                self.shortcut_title = description;
                self.replace_dialog = None;
                self.editing = None;

                let mut tasks = vec![cosmic::task::message(
                    crate::app::Message::OpenContextDrawer(self.entity),
                )];

                if let Some(model) = self.shortcut_models.get_mut(id)
                    && let first = model.first_shown(self.workspace_layout)
                    && let Some(shortcut) = model.bindings.get_mut(first)
                {
                    // WMDE: not the present key, whose modifiers would be added to the new one.
                    shortcut.pending = Binding::default();

                    shortcut.input = shortcut.binding.to_string();
                    self.editing = Some(first);
                    tasks.push(widget::text_input::focus(shortcut.id.clone()));
                    tasks.push(widget::text_input::select_all(shortcut.id.clone()));
                }

                // WMDE: focusing the field from here does not send its `on_focus`.
                tasks.push(
                    keyboard_shortcuts_inhibit::inhibit_shortcuts(self.editing.is_some()).discard(),
                );

                return Task::batch(tasks);
            }
            ShortcutMessage::SubmitBinding(_) => {}
            ShortcutMessage::ProtocolUnavailable => {
                tracing::error!("shortcut inhibit protocol is unavailable");
            }
            ShortcutMessage::Inhibited(v) => {
                panic!("{}", v);
            }
            ShortcutMessage::ModifiersChanged(modifiers) => {
                if let Some((short_id, id)) = self.shortcut_context.zip(self.editing)
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                    && let Some(shortcut) = model.bindings.get_mut(id)
                {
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
                    let old = std::mem::replace(&mut shortcut.pending.modifiers, cfg_modifiers);

                    if shortcut.pending.keycode.is_none() && modifiers.is_empty() {
                        if old.logo {
                            shortcut.pending.modifiers = old;
                            shortcut.input = shortcut.pending.to_string();
                            // XX for now avoid applying the keycode
                            shortcut.binding.keycode = None;
                            return Task::batch(vec![
                                keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                                self.submit_binding(id),
                                cosmic::widget::text_input::focus(
                                    self.add_keybindings_button_id.clone(),
                                ),
                            ]);
                        } else if old.alt || old.ctrl || old.shift {
                            self.editing = None;
                            shortcut.reset();
                            return Task::batch(vec![
                                cosmic::widget::text_input::focus(
                                    self.add_keybindings_button_id.clone(),
                                ),
                                keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                            ]);
                        }
                    }
                    shortcut.input = shortcut.pending.to_string();
                }
            }
            // libcosmic requires we set on_tab() and manually process here
            // otherwise it'll consume the tab key event for navigation
            ShortcutMessage::TabPressed => {
                if let Some((short_id, id)) = self.shortcut_context.zip(self.editing)
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                    && let Some(shortcut) = model.bindings.get_mut(id)
                {
                    shortcut.pending.key = Some(xkeysym::Keysym::Tab);
                    shortcut.pending.keycode = None;
                    shortcut.input = shortcut.pending.to_string();
                    return Task::batch(vec![
                        keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                        self.submit_binding(id),
                        cosmic::widget::text_input::focus(self.add_keybindings_button_id.clone()),
                    ]);
                }
            }
            ShortcutMessage::KeyReleased(keycode, _, _) => {
                if let Some((short_id, id)) = self.shortcut_context.zip(self.editing)
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                    && let Some(shortcut) = model.bindings.get_mut(id)
                {
                    // if the currently selected shortcut matches, finish selecting shortcut
                    if shortcut.pending.key.is_some()
                        && shortcut.pending.keycode.is_some_and(|k| k == keycode)
                    {
                        if shortcut.pending.modifiers
                            != cosmic_settings_config::shortcuts::Modifiers::new()
                            || shortcut.pending.key.is_some_and(|key| {
                                !cosmic_settings_config::shortcuts::is_forbidden_unmodified_keysym(
                                    key,
                                )
                            })
                        {
                            shortcut.input = shortcut.pending.to_string();
                            // XX for now avoid applying the keycode
                            shortcut.binding.keycode = None;
                            return Task::batch(vec![
                                keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                                self.submit_binding(id),
                                cosmic::widget::text_input::focus(
                                    self.add_keybindings_button_id.clone(),
                                ),
                            ]);
                        }

                        self.editing = None;
                        shortcut.reset();
                        return Task::batch(vec![
                            cosmic::widget::text_input::focus(
                                self.add_keybindings_button_id.clone(),
                            ),
                            keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                        ]);
                    }
                }
            }
            ShortcutMessage::KeyPressed(keycode, unmodified_keysym, location, modifiers) => {
                if unmodified_keysym == Key::Named(Named::Escape) && modifiers.is_empty() {
                    if let Some((short_id, id)) = self.shortcut_context.zip(self.editing)
                        && let Some(model) = self.shortcut_models.get_mut(short_id)
                        && let Some(binding) = model.bindings.get_mut(id)
                    {
                        binding.reset();
                        self.editing = None;
                        return Task::batch(vec![
                            cosmic::widget::text_input::focus(
                                self.add_keybindings_button_id.clone(),
                            ),
                            keyboard_shortcuts_inhibit::inhibit_shortcuts(false).discard(),
                        ]);
                    }
                    return Task::none();
                }
                if let Some((short_id, id)) = self.shortcut_context.zip(self.editing)
                    && let Some(model) = self.shortcut_models.get_mut(short_id)
                    && let Some(shortcut) = model.bindings.get_mut(id)
                {
                    shortcut.pending.keycode = Some(keycode);
                    shortcut.pending.key =
                        super::keys::keysym(keycode, unmodified_keysym, location);
                }
            }
        }

        Task::none()
    }

    #[cfg(feature = "wayland")]
    pub(crate) fn subscription(
        &self,
        _core: &cosmic::Core,
    ) -> cosmic::iced::Subscription<ShortcutMessage> {
        if self.editing.is_some() && self.replace_dialog.is_none() {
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
                    super::keys::scancode(physical_key)
                        .map(|code| ShortcutMessage::KeyPressed(code, key, location, modifiers))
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
                    super::keys::scancode(physical_key)
                        .map(|code| ShortcutMessage::KeyReleased(code, key, location))
                }
                iced::event::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(e)) => {
                    Some(ShortcutMessage::ModifiersChanged(e))
                }

                _ => None,
            })
        } else {
            cosmic::iced::Subscription::none()
        }
    }

    pub(super) fn view(&self) -> Element<'_, ShortcutMessage> {
        self.shortcut_models
            .iter()
            .map(|(id, shortcut)| shortcut_item(self.custom, id, shortcut, self.workspace_layout))
            .fold(widget::list_column(), widget::ListColumn::add)
            .into()
    }

    fn submit_binding(&mut self, id: usize) -> Task<crate::app::Message> {
        // WMDE: whatever comes of it, the keys are no longer captured.
        self.editing = None;

        if let Some(short_id) = self.shortcut_context {
            let mut apply_binding = None;

            // Check for conflicts with the new binding.
            if let Some(model) = self.shortcut_models.get_mut(short_id)
                && let Some(shortcut) = model.bindings.get_mut(id)
            {
                if shortcut.input.is_empty() {
                    return Task::none();
                }

                match Binding::from_str(&shortcut.input) {
                    Ok(new_binding) => {
                        if shortcut.binding == new_binding {
                            return Task::none();
                        }

                        if !new_binding.is_set() {
                            shortcut.reset();
                            return Task::none();
                        }

                        if let Some(action) = self.config_contains(&new_binding) {
                            let name = super::action_name(&action, &self.shortcuts_system_config());
                            self.replace_dialog = Some((id, new_binding, action, name));
                            return Task::none();
                        }

                        apply_binding = Some(new_binding);
                    }

                    Err(why) => {
                        tracing::error!(why, "keybinding input invalid");
                        shortcut.reset();
                    }
                }
            }

            // Apply if no conflict was found.
            if let Some(mut new_binding) = apply_binding
                && let Some(model) = self.shortcut_models.get_mut(short_id)
                && let name = model.own_name()
                && let Some(shortcut) = model.bindings.get_mut(id)
            {
                new_binding.description = name;
                let prev_binding = mem::replace(&mut shortcut.binding, new_binding.clone());
                shortcut.is_saved = true;
                shortcut.reset();

                if self.editing == Some(id) {
                    self.editing = None;
                }

                let action = model.action.clone();
                // WMDE: from here on this is the new key, which the system may not have.
                let is_new_default = self
                    .config
                    .get::<Shortcuts>("defaults")
                    .is_ok_and(|defaults| defaults.0.get(&new_binding) == Some(&action));
                if mem::replace(&mut shortcut.is_default, is_new_default) {
                    self.config_add(Action::Disable, prev_binding);
                } else {
                    self.config_remove(&prev_binding);
                }
                self.config_add(action, new_binding);
                return cosmic::widget::text_input::focus(self.add_keybindings_button_id.clone());
            }
        }

        Task::none()
    }
}

fn context_drawer<'a>(
    title: &'a str,
    shortcuts: &'a Slab<ShortcutModel>,
    editing: Option<usize>,
    add_keybindings_id: widget::Id,
    id: usize,
    show_action: bool,
    layout: WorkspaceLayout,
) -> Element<'a, ShortcutMessage> {
    let cosmic::cosmic_theme::Spacing {
        space_xs, space_l, ..
    } = theme::spacing();

    let model = &shortcuts[id];

    let action = show_action.then(|| {
        let description = if let Action::Spawn(task) = &model.action {
            Cow::Borrowed(task.as_str())
        } else {
            Cow::Owned(super::localize_action(&model.action))
        };

        text::body(description)
    });

    let bindings = model.bindings.iter().enumerate().fold(
        widget::list_column(),
        |section, (_, (bind_id, shortcut))| {
            let editing = editing == Some(bind_id);
            // WMDE: in words; what is typed here is ignored, so they never come back as text.
            let text = if !editing && shortcut.binding.is_set() {
                super::keys::label(&shortcut.binding)
            } else {
                super::keys::label_of_input(&shortcut.input)
            };

            let input = widget::editable_input("", text, editing, move |enable| {
                ShortcutMessage::EditBinding(bind_id, enable)
            })
            .select_on_focus(true)
            .on_focus(ShortcutMessage::EditBinding(bind_id, true))
            .on_input(move |text| ShortcutMessage::InputBinding(bind_id, text))
            .on_unfocus(ShortcutMessage::SubmitBinding(bind_id))
            .on_submit(move |_| ShortcutMessage::SubmitBinding(bind_id))
            .on_tab(ShortcutMessage::TabPressed) // capture Tab to prevent focus navigation
            .padding([0, space_xs])
            .id(shortcut.id.clone())
            .into();

            let mut children = Vec::with_capacity(2);
            children.push(input);

            if shortcut.is_saved {
                // WMDE: an unlabelled button pressed against the input field, while the
                // labelled button next to it does the opposite.
                let delete_button = widget::tooltip(
                    widget::button::icon(icon::from_name("edit-delete-symbolic"))
                        .on_press(ShortcutMessage::DeleteBinding(bind_id)),
                    text::body(fl!("remove-keybinding")),
                    widget::tooltip::Position::Top,
                )
                .into();
                children.push(delete_button);
            }

            let row = settings::item_row(children).align_y(Alignment::Center);

            // WMDE: the row of the action leaves such a key out, so its panel says why.
            if !editing && model.ignores(&shortcut.binding, layout) {
                section.add(
                    widget::column::with_capacity(2)
                        .push(row)
                        .push(text::caption(fl!("shortcut-across-workspaces"))),
                )
            } else {
                section.add(row)
            }
        },
    );

    let reset_keybinding_button = if model.modified == 0 || show_action {
        None
    } else {
        let button = widget::button::standard(fl!("reset-to-default"))
            .on_press(ShortcutMessage::ResetBindings);
        Some(button)
    };

    let add_keybinding_button = widget::button::standard(fl!("add-another-keybinding"))
        .id(add_keybindings_id)
        .on_press_maybe(if model.bindings.iter().any(|(_, b)| !b.is_saved) {
            None
        } else {
            Some(ShortcutMessage::AddAnotherKeybinding)
        });

    let button_container = widget::row::with_capacity(2)
        .push_maybe(reset_keybinding_button)
        .push(add_keybinding_button)
        .spacing(space_xs)
        .apply(widget::container)
        .width(Length::Fill)
        .align_x(Alignment::End);

    widget::column::with_capacity(if show_action { 4 } else { 3 })
        .push(widget::text::heading(title))
        .spacing(space_l)
        .push_maybe(action)
        .push(bindings)
        .push(button_container)
        .into()
}

/// Display a shortcut as a list item
fn shortcut_item(
    custom: bool,
    id: usize,
    data: &ShortcutModel,
    layout: WorkspaceLayout,
) -> list::ListButton<'_, ShortcutMessage> {
    let bindings = data
        .shown(layout)
        .map(|(_, shortcut)| text::body(super::keys::label(&shortcut.binding)).into())
        .collect::<Vec<_>>();

    let shortcuts: Element<ShortcutMessage> = if bindings.is_empty() {
        text::body(fl!("disabled")).into()
    } else {
        widget::column::with_children(bindings)
            .align_x(Alignment::End)
            .into()
    };

    let modified = if data.modified == 0 {
        None
    } else {
        Some(text::body(fl!("modified", count = data.modified)))
    };

    let control = widget::row::with_capacity(4)
        .push_maybe(modified)
        .push(shortcuts)
        .push(icon::from_name("go-next-symbolic").size(16))
        .push_maybe(custom.then(|| {
            // WMDE: the row itself is clickable and carries a go-next arrow, so the bare
            // bin next to it has to say that it removes rather than opens.
            widget::tooltip(
                widget::button::icon(icon::from_name("edit-delete-symbolic"))
                    .on_press(ShortcutMessage::DeleteShortcut(id)),
                text::body(fl!("custom-shortcuts", "remove")),
                widget::tooltip::Position::Top,
            )
        }))
        .align_y(Alignment::Center)
        .spacing(8);

    settings::item::builder(&data.description)
        .flex_control(control)
        .align_items(Alignment::Center)
        .spacing(16)
        .width(Length::Shrink)
        .apply(list::button)
        .on_press(ShortcutMessage::ShowShortcut(id, data.description.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arrows of `action` in its row, with the shipped keys of the system.
    fn row(action: Action, layout: WorkspaceLayout) -> Vec<String> {
        let keys = |modifiers: &str, next: bool| {
            let keys = if next {
                ["Right", "Down", "l", "j"]
            } else {
                ["Left", "Up", "h", "k"]
            };
            keys.map(|key| Binding::from_str(&format!("{modifiers}+{key}")).unwrap())
        };
        let shortcuts = Shortcuts(
            [
                (Action::NextWorkspace, keys("Super+Ctrl", true)),
                (Action::PreviousWorkspace, keys("Super+Ctrl", false)),
                (Action::MoveToNextWorkspace, keys("Super+Ctrl+Shift", true)),
                (
                    Action::MoveToPreviousWorkspace,
                    keys("Super+Ctrl+Shift", false),
                ),
                (Action::NextWindow, keys("Super+Alt", true)),
            ]
            .into_iter()
            .flat_map(|(action, keys)| keys.map(|key| (key, action.clone())))
            .collect(),
        );

        ShortcutModel::new(&shortcuts, &shortcuts, action)
            .shown(layout)
            .map(|(_, shortcut)| shortcut.binding.to_string())
            .collect()
    }

    #[test]
    fn a_row_shows_the_arrows_along_the_workspaces() {
        for (layout, next, previous) in [
            (WorkspaceLayout::Vertical, ["Down", "j"], ["Up", "k"]),
            (WorkspaceLayout::Horizontal, ["Right", "l"], ["Left", "h"]),
        ] {
            for (action, modifiers, keys) in [
                (Action::NextWorkspace, "Super+Ctrl", next),
                (Action::PreviousWorkspace, "Super+Ctrl", previous),
                (Action::MoveToNextWorkspace, "Super+Ctrl+Shift", next),
                (
                    Action::MoveToPreviousWorkspace,
                    "Super+Ctrl+Shift",
                    previous,
                ),
            ] {
                assert_eq!(
                    row(action, layout),
                    keys.map(|key| format!("{modifiers}+{key}"))
                );
            }
        }
    }

    #[test]
    fn arrows_of_other_actions_are_all_shown() {
        for layout in [WorkspaceLayout::Vertical, WorkspaceLayout::Horizontal] {
            assert_eq!(row(Action::NextWindow, layout).len(), 3);
        }
    }
}
