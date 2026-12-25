// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: one settings page per installed applet.
//!
//! Every applet gets an instance of this one type. That is legal because
//! `Binder::register_page` takes an instance and, unlike `register::<P>()`, does not
//! record the type in `typed_page_ids` - so the "one page per Rust type" limit does not
//! apply here. It also means the usual `page_mut::<P>()` routing does not work for these
//! pages: every message carries the entity of the page it came from, and
//! [`super::update`] dispatches on that.

use super::schema::model::{Control, Group, Row, Schema, Setting};
use super::{
    Message, control,
    store::{self, Store},
};
use crate::pages::desktop::panel::applets_inner::Applet;
use cosmic::Task;
use cosmic_settings_page::{self as page, Section, section};
use slab::Slab;
use slotmap::Key;
use slotmap::SlotMap;
use std::collections::HashMap;
use std::path::PathBuf;

pub struct Page {
    entity: page::Entity,
    /// Stable across runs, and what `activate_page` remembers as the last page open.
    id: String,
    applet: Applet<'static>,
    /// `None` when the applet ships no schema. The page still exists and says so:
    /// leaving it out would read as "no such applet".
    schema: Option<Schema>,
    /// Current raw RON text per setting slot; `None` until the page is first entered.
    values: Vec<Option<String>>,
    /// The text field being edited and what has been typed into it. Kept out of `values`
    /// so that an abandoned edit leaves the stored value alone.
    editing: Option<(usize, String)>,
    store: Option<Store>,
    /// The pictures an `Icon` setting offers, per slot. Gathered on entering the page
    /// rather than in `view`, which runs on every event and would list directories each
    /// time.
    icons: HashMap<usize, Vec<PathBuf>>,
}

impl Page {
    /// The settings page of one part of the desktop that is not an applet: no panel owns
    /// it, so there is no parent to namespace the id by.
    pub fn for_component(applet: Applet<'static>, schema: Option<Schema>) -> Self {
        let mut page = Self::new("", applet, schema);
        page.id = format!("component:{}", page.applet.id);
        page
    }

    pub fn new(parent_id: &str, applet: Applet<'static>, schema: Option<Schema>) -> Self {
        let values = vec![None; schema.as_ref().map_or(0, |schema| schema.slots)];

        Self {
            entity: page::Entity::null(),
            // Namespaced by parent so the panel's copy and the dock's copy of an applet
            // page stay distinct: `find_page_by_id` returns the first match, and two
            // pages sharing an id would make one of them unreachable.
            id: format!("applet:{parent_id}:{}", applet.id),
            applet,
            schema,
            values,
            editing: None,
            store: None,
            icons: HashMap::new(),
        }
    }

    /// Raw RON text per slot, for the controls to render.
    pub fn values(&self) -> &[Option<String>] {
        &self.values
    }

    /// The text field being edited, if it is this slot.
    pub fn draft(&self, slot: usize) -> Option<&str> {
        match &self.editing {
            Some((editing, text)) if *editing == slot => Some(text.as_str()),
            _ => None,
        }
    }

    pub fn entity(&self) -> page::Entity {
        self.entity
    }

    /// The pictures an `Icon` setting offers, as last gathered.
    pub fn icons(&self, slot: usize) -> &[PathBuf] {
        self.icons.get(&slot).map_or(&[], Vec::as_slice)
    }

    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        match message {
            Message::Surface(action) => {
                return cosmic::task::message(crate::app::Message::Surface(action));
            }

            Message::Toggle { slot, value, .. } => {
                self.write(slot, if value { "true" } else { "false" }.to_owned());
            }

            Message::Choose { slot, item, .. } => {
                if let Some(value) = self.option_value(slot, item) {
                    self.write(slot, value);
                }
            }

            Message::Number { slot, value, .. } => {
                if let Some(text) = self.number_text(slot, Some(value)) {
                    self.write(slot, text);
                }
            }

            Message::NumberEnabled { slot, enabled, .. } => {
                // Switching the toggle back on has to put SOMETHING in the key, and the
                // schema default is the only value that is known to make sense to the
                // applet; the range minimum is the fallback when there is no default.
                let value = enabled.then(|| self.number_default(slot));
                if let Some(text) = self.number_text(slot, value.flatten()) {
                    self.write(slot, text);
                }
            }

            Message::Slide { slot, value, .. } => {
                if let Some(text) = self.number_text(slot, Some(value)) {
                    self.write(slot, text);
                }
            }

            Message::TextDraft { slot, text, .. } => {
                let text = match self.text_limit(slot) {
                    Some(limit) => text.chars().take(limit).collect(),
                    None => text,
                };
                self.editing = Some((slot, text));
            }

            Message::TextEditing { slot, editing, .. } => {
                if editing {
                    let current = self.text_value(slot);
                    self.editing = Some((slot, current));
                } else {
                    self.commit_text(slot);
                }
            }

            Message::TextCommit { slot, .. } => self.commit_text(slot),

            Message::Reset { .. } => self.reset(),

            Message::IconPick { slot, path, .. } => {
                self.write(slot, store::format_text(&path));
            }

            #[cfg(feature = "xdg-portal")]
            Message::IconFile { page, slot } => {
                let Some(Control::Icon(pick)) = self.setting(slot).map(|s| &s.control) else {
                    return Task::none();
                };
                let description = fl!("applet-settings-icon-files");
                let filter = pick.extensions.iter().fold(
                    cosmic::dialog::file_chooser::FileFilter::new(&description),
                    |filter, ext| filter.glob(&format!("*.{ext}")),
                );

                return cosmic::task::future(async move {
                    let chosen = cosmic::dialog::file_chooser::open::Dialog::new()
                        .modal(true)
                        .title(fl!("applet-settings-icon-title"))
                        .filter(filter)
                        .open_file()
                        .await;

                    match chosen.map(|response| response.url().to_file_path()) {
                        Ok(Ok(path)) => Message::IconPick {
                            page,
                            slot,
                            path: path.to_string_lossy().into_owned(),
                        }
                        .into(),
                        Ok(Err(())) => {
                            tracing::warn!("chosen icon is not a local file");
                            crate::app::Message::None
                        }
                        // Cancelling the dialog lands here too; there is nothing to do.
                        Err(why) => {
                            tracing::debug!(?why, "no icon file chosen");
                            crate::app::Message::None
                        }
                    }
                });
            }

            #[cfg(not(feature = "xdg-portal"))]
            Message::IconFile { .. } => {}

            Message::Launch { exec, .. } => {
                // Detached on purpose: the program the applet ships owns its own window,
                // and Settings has no business waiting on it.
                let executable =
                    cosmic_launch::CustomExecutable::new(self.applet.id.to_string(), exec);
                return cosmic::task::future(async move {
                    if let Err(why) = cosmic_launch::Launcher::new(&executable)
                        .spawn_detached(&[] as &[&str])
                        .await
                    {
                        tracing::error!(?why, "failed to launch the program of the applet");
                    }
                    crate::app::Message::None
                });
            }
        }

        Task::none()
    }

    fn commit_text(&mut self, slot: usize) {
        let Some((editing, text)) = self.editing.take() else {
            return;
        };

        // Nothing changed, so nothing is written. Without this, giving a text field the
        // focus and clicking away would turn "never set" into an empty string and lose
        // the default the applet would otherwise have used.
        if editing != slot || text == self.text_value(slot) {
            return;
        }

        self.write(slot, store::format_text(&text));
    }

    /// The string a text field shows: what is stored, else what the schema declares.
    fn text_value(&self, slot: usize) -> String {
        let declared = self.setting(slot).and_then(|setting| setting.default.as_deref());

        self.values
            .get(slot)
            .and_then(Option::as_deref)
            .or(declared)
            .and_then(store::as_text)
            .unwrap_or_default()
    }

    /// Put every key the schema names back to the value the applet's package installed,
    /// falling back to the schema's own default. A key with neither is left alone: there
    /// is no API to unset one, and guessing would be worse than doing nothing.
    fn reset(&mut self) {
        let Some(schema) = self.schema.as_ref() else {
            return;
        };

        let restore: Vec<(usize, String)> = schema
            .groups
            .iter()
            .flat_map(|group| &group.rows)
            .filter_map(|row| match row {
                Row::Setting(setting) => {
                    let value = self
                        .store
                        .as_ref()
                        .and_then(|store| store.system_default(&setting.key))
                        .or_else(|| setting.default.clone())?;
                    Some((setting.slot, value))
                }
                _ => None,
            })
            .collect();

        for (slot, value) in restore {
            self.write(slot, value);
        }
    }

    /// Render a number for the config the way this setting declares it.
    fn number_text(&self, slot: usize, value: Option<f64>) -> Option<String> {
        let (decimals, optional) = match &self.setting(slot)?.control {
            Control::Number(number) => (number.decimals, number.optional),
            Control::Slider(slider) => (slider.decimals, false),
            _ => return None,
        };

        Some(if optional {
            store::format_optional_number(value, decimals)
        } else {
            store::format_number(value?, decimals)
        })
    }

    /// The value an optional number returns to when its toggle is switched back on.
    fn number_default(&self, slot: usize) -> Option<f64> {
        let setting = self.setting(slot)?;
        let Control::Number(number) = &setting.control else {
            return None;
        };

        let declared = setting.default.as_deref().and_then(|text| {
            if number.optional {
                store::as_optional_number(text).flatten()
            } else {
                store::as_number(text)
            }
        });

        Some(declared.unwrap_or(number.min))
    }

    fn text_limit(&self, slot: usize) -> Option<usize> {
        match &self.setting(slot)?.control {
            Control::Text(field) => field.max_len,
            _ => None,
        }
    }

    /// Write one key and, if it landed, remember the new value.
    ///
    /// One key at a time, never `write_entry`: the schema does not describe every field
    /// of the owner's config, and writing the struct would erase the rest.
    fn write(&mut self, slot: usize, value: String) {
        let Some(key) = self.setting(slot).map(|setting| setting.key.clone()) else {
            return;
        };

        let wrote = self
            .store
            .as_ref()
            .is_some_and(|store| store.write(&key, &value));

        if wrote && let Some(current) = self.values.get_mut(slot) {
            *current = Some(value);
        }
    }

    fn option_value(&self, slot: usize, item: usize) -> Option<String> {
        match &self.setting(slot)?.control {
            Control::Choice { items, .. } => items.get(item).map(|item| item.value.clone()),
            _ => None,
        }
    }

    fn setting(&self, slot: usize) -> Option<&Setting> {
        self.schema.as_ref()?.groups.iter().find_map(|group| {
            group.rows.iter().find_map(|row| match row {
                Row::Setting(setting) if setting.slot == slot => Some(setting),
                _ => None,
            })
        })
    }

    /// Re-read every key the schema names.
    ///
    /// Reads are a handful of small files, so this runs inline the way `time::date` and
    /// the panel pages read their config; there is no blocking collection to push onto a
    /// worker thread.
    fn reload(&mut self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };

        let Some(schema) = self.schema.as_ref() else {
            return;
        };

        let mut values = vec![None; schema.slots];
        for group in &schema.groups {
            for row in &group.rows {
                if let Row::Setting(setting) = row
                    && let Some(slot) = values.get_mut(setting.slot)
                {
                    *slot = store.read(&setting.key);
                }
            }
        }

        self.values = values;

        self.icons = schema
            .groups
            .iter()
            .flat_map(|group| &group.rows)
            .filter_map(|row| match row {
                Row::Setting(Setting {
                    slot,
                    control: Control::Icon(pick),
                    ..
                }) => Some((*slot, icon_files(&pick.dir, &pick.extensions))),
                _ => None,
            })
            .collect();
    }
}

/// Every file with one of `extensions` in `dir` under the XDG data directories, the
/// user's own first, sorted by name within each and without repeats.
fn icon_files(dir: &str, extensions: &[String]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(home) if !home.is_empty() => roots.push(PathBuf::from(home)),
        _ => {
            if let Some(home) = std::env::var_os("HOME") {
                roots.push(PathBuf::from(home).join(".local/share"));
            }
        }
    }
    match std::env::var("XDG_DATA_DIRS") {
        Ok(dirs) if !dirs.is_empty() => {
            roots.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
        }
        _ => roots.extend(["/usr/local/share", "/usr/share"].map(PathBuf::from)),
    }

    let mut found: Vec<PathBuf> = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
            })
            .map(|path| path.canonicalize().unwrap_or(path))
            .collect();
        files.sort();
        for file in files {
            if !found.contains(&file) {
                found.push(file);
            }
        }
    }
    found
}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn info(&self) -> page::Info {
        // Title, description and icon come from the `.desktop` file the applet already
        // has to ship, so a schema never restates them and never contradicts the applet
        // list a click away.
        let icon = if self.applet.icon.is_empty() {
            "application-x-executable-symbolic".to_owned()
        } else {
            self.applet.icon.to_string()
        };

        page::Info::new(self.id.clone(), icon)
            .title(self.applet.name.to_string())
            .description(self.applet.description.to_string())
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        let Some(schema) = self.schema.as_ref() else {
            return Some(vec![sections.insert(message(fl!("applet-settings-none")))]);
        };

        if schema.too_new {
            return Some(vec![sections.insert(message(fl!("applet-settings-too-new")))]);
        }

        if schema.groups.is_empty() {
            return Some(vec![sections.insert(message(fl!("applet-settings-none")))]);
        }

        let mut content: Vec<_> = (0..schema.groups.len())
            .map(|index| sections.insert(group_section(index, &schema.groups[index])))
            .collect();

        content.push(sections.insert(reset_section()));
        Some(content)
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        if self.store.is_none()
            && let Some(schema) = self.schema.as_ref()
        {
            // Opened here rather than at registration: `Config::new` creates the user's
            // config directory, and doing that for every installed applet at startup
            // would leave directories behind for applets that were never run.
            self.store = Store::open(&schema.config);
        }

        self.reload();
        Task::none()
    }
}

/// A section rendering one group of the schema.
///
/// The group is looked up by index at draw time instead of being captured: `content()`
/// runs before `set_id()`, so a closure that captured page state here would capture it
/// from the instance as it was at registration - including a null entity.
fn group_section(index: usize, group: &Group) -> Section<crate::pages::Message> {
    let mut descriptions = Slab::new();
    for row in &group.rows {
        if let Row::Setting(setting) = row {
            descriptions.insert(setting.label.clone());
        }
    }

    Section::default()
        .title(group.title.clone())
        .descriptions(descriptions)
        .view::<Page>(move |binder, page, _section| {
            match page.schema.as_ref().and_then(|s| s.groups.get(index)) {
                Some(group) => control::group(binder, group, page),
                None => cosmic::widget::space().into(),
            }
        })
}

/// The "reset to defaults" button, one per page rather than one per row.
///
/// Placed at the foot of the page in the shape the panel page already uses
/// (`desktop::panel::inner::reset_button`), and marked `search_ignore` because a button
/// is not a setting and has no business turning up in search results.
fn reset_section() -> Section<crate::pages::Message> {
    Section::default()
        .search_ignore()
        .view::<Page>(move |_binder, page, _section| {
            cosmic::widget::button::standard(fl!("applet-settings-reset"))
                .on_press(
                    Message::Reset {
                        page: page.entity,
                    }
                    .into(),
                )
                .into()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r#"
(
    schema: 1,
    config: (id: "fun.example.Test", version: 1),
    groups: [(
        title: { "": "G" },
        rows: [Setting(
            key: "city",
            label: { "": "City" },
            control: Text(max_len: 64),
            default: "\"Kyiv\"",
        )],
    )],
)
"#;

    fn page() -> Page {
        let schema = super::super::schema::discover::parse(SCHEMA, &[]).expect("schema parses");
        Page::new("panel_applets", Applet::default(), Some(schema))
    }

    /// Focusing a text field and leaving it must not overwrite anything.
    ///
    /// The draft is seeded from the value in force - the schema's default when nothing is
    /// stored - so an untouched field commits the value it already had, and the commit is
    /// skipped. Seeding from the stored value alone turned "never set" into an empty
    /// string, which would have blanked a city name the applet was relying on.
    #[test]
    fn an_untouched_text_field_writes_nothing() {
        let mut page = page();
        let entity = page.entity();

        page.update(Message::TextEditing {
            page: entity,
            slot: 0,
            editing: true,
        });
        assert_eq!(page.draft(0), Some("Kyiv"), "seeded from the schema default");

        page.update(Message::TextEditing {
            page: entity,
            slot: 0,
            editing: false,
        });
        assert_eq!(page.draft(0), None, "editing ended");
        assert_eq!(page.values()[0], None, "and nothing was stored");
    }

    #[test]
    fn a_cleared_text_field_is_a_real_change() {
        let mut page = page();
        let entity = page.entity();

        page.update(Message::TextEditing {
            page: entity,
            slot: 0,
            editing: true,
        });
        page.update(Message::TextDraft {
            page: entity,
            slot: 0,
            text: String::new(),
        });

        assert_eq!(page.draft(0), Some(""));
        // Deliberately emptying the field differs from the value in force, so it would be
        // written; there is no store here, so only the intent is asserted.
        assert_ne!(page.draft(0).unwrap(), page.text_value(0));
    }

    #[test]
    fn max_len_is_enforced_while_typing() {
        let mut page = page();
        let entity = page.entity();

        page.update(Message::TextDraft {
            page: entity,
            slot: 0,
            text: "x".repeat(100),
        });

        assert_eq!(page.draft(0).map(str::len), Some(64));
    }
}

/// A section that states why there is nothing to configure.
fn message(text: String) -> Section<crate::pages::Message> {
    Section::default()
        .search_ignore()
        .view::<Page>(move |_binder, _page, _section| control::message(text.clone()))
}
