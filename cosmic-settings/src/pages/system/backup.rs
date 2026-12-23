// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: the settings in a file, to bring them to another computer, and snapshots of them on
//! this one, to go back to.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use cosmic::dialog::file_chooser::{self, FileFilter};
use cosmic::iced::core::text::Wrapping;
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, button, icon, settings, text};
use cosmic::{Apply, Element, Task};
use cosmic_settings_config::shortcuts::Action;
use cosmic_settings_page::{self as page, Section, section};
use slotmap::SlotMap;
use wmde_settings_backup::snapshots::{self, Snapshot};
use wmde_settings_backup::{
    Archive, Command, Dirs, Error, Kind, Machine, Note, Report, Trigger, Version, shown,
};

use crate::pages::input::keyboard::shortcuts::{keys, localize_action};
use crate::pages::time::date::format_moment;

/// The height a list in a dialog may take before it scrolls.
const LIST_HEIGHT: f32 = 240.0;

/// Whether an unfinished import was undone, at this start or at an earlier one the user was not
/// told of.
static RECOVERED: OnceLock<bool> = OnceLock::new();

type Outcome<T> = Result<T, Arc<Error>>;

#[derive(Clone, Debug)]
pub enum Message {
    Loaded(Outcome<Vec<Snapshot>>),
    /// Asks where to write the file.
    Export,
    Exported(Outcome<Vec<Note>>),
    /// Asks which file to read.
    Import,
    /// The file was read and checked, nothing is changed yet.
    Opened(Outcome<Arc<Incoming>>),
    Create,
    Created(Outcome<Vec<Note>>),
    Restore(Snapshot),
    Remove(Snapshot),
    Removed(Outcome<()>),
    /// The user agreed to what the dialog asks. `commands`: with the new commands of the file.
    Confirm {
        commands: bool,
    },
    /// The settings are replaced.
    Applied(Outcome<Report>),
    /// The file dialog was closed without a file.
    NoFile,
    CloseDialog,
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Backup(message)
    }
}

impl From<Message> for crate::app::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Backup(message).into()
    }
}

/// A file to import, and what in it the user has to know about before.
#[derive(Debug)]
pub struct Incoming {
    archive: Archive,
    commands: Vec<Command>,
}

#[derive(Debug)]
enum Dialog {
    Import(Arc<Incoming>),
    Restore(Snapshot),
    Remove(Snapshot),
    Told {
        title: String,
        body: String,
        details: Vec<String>,
        failed: bool,
        /// The settings are not what the pages of this program have read.
        replaced: bool,
    },
}

#[derive(Debug, Default)]
pub struct Page {
    entity: page::Entity,
    snapshots: Vec<Snapshot>,
    dialog: Option<Dialog>,
    busy: bool,
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn info(&self) -> page::Info {
        page::Info::new("settings-backup", "document-save-symbolic")
            .title(fl!("settings-backup"))
            .description(fl!("settings-backup", "desc"))
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![
            sections.insert(file_section()),
            sections.insert(snapshots_section()),
        ])
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        load().map(Into::into)
    }

    fn dialog_cancel(&self) -> Option<crate::pages::Message> {
        (self.dialog.is_some() && !self.busy).then(|| Message::CloseDialog.into())
    }

    fn dialog(&self) -> Option<Element<'_, crate::pages::Message>> {
        let ready = |message: Message| (!self.busy).then_some(message);
        let cancel = || button::standard(fl!("cancel")).on_press_maybe(ready(Message::CloseDialog));
        let confirm = Message::Confirm { commands: true };

        let dialog: Element<'_, Message> = match self.dialog.as_ref()? {
            Dialog::Import(incoming) => {
                let archive = &incoming.archive;
                let mut dialog = widget::dialog()
                    .title(fl!("settings-backup-import"))
                    .body(fl!(
                        "settings-backup-import",
                        "body",
                        date = when(&archive.created),
                        version = archive.stack.to_string()
                    ))
                    .primary_action(button::suggested(fl!("import")).on_press_maybe(ready(confirm)))
                    .secondary_action(cancel());
                if !incoming.commands.is_empty() {
                    dialog = dialog
                        .control(command_list(&incoming.commands))
                        .tertiary_action(
                            button::standard(fl!("settings-backup-import", "without-commands"))
                                .on_press_maybe(ready(Message::Confirm { commands: false })),
                        );
                }
                dialog.into()
            }

            Dialog::Restore(snapshot) => widget::dialog()
                .title(fl!("settings-backup-restore"))
                .body(fl!(
                    "settings-backup-restore",
                    "body",
                    date = when(&snapshot.created)
                ))
                .primary_action(
                    button::suggested(fl!("settings-backup-snapshots", "restore"))
                        .on_press_maybe(ready(confirm)),
                )
                .secondary_action(cancel())
                .into(),

            Dialog::Remove(snapshot) => widget::dialog()
                .title(fl!("settings-backup-remove"))
                .body(fl!(
                    "settings-backup-remove",
                    "body",
                    date = when(&snapshot.created)
                ))
                .primary_action(button::destructive(fl!("remove")).on_press_maybe(ready(confirm)))
                .secondary_action(cancel())
                .into(),

            Dialog::Told {
                title,
                body,
                details,
                failed,
                ..
            } => {
                let mut alert =
                    widget::alert(title.as_str(), Message::CloseDialog).body(body.as_str());
                if *failed {
                    alert = alert.icon(icon::from_name("dialog-error-symbolic").size(64));
                }
                if details.is_empty() {
                    alert.into()
                } else {
                    alert.control(detail_list(details)).into()
                }
            }
        };
        Some(dialog.map(Into::into))
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        match message {
            Message::Loaded(Ok(snapshots)) => self.snapshots = snapshots,

            Message::Loaded(Err(why)) => {
                tracing::error!(%why, "failed to list the snapshots of the settings");
            }

            Message::Export => {
                self.busy = true;
                return cosmic::task::future(async {
                    crate::app::Message::from(match ask_where_to_export().await {
                        Some(path) => Message::Exported(
                            blocking(move |dirs| {
                                wmde_settings_backup::export(dirs, stack(), &path)
                                    .map(|exported| exported.notes)
                            })
                            .await,
                        ),
                        None => Message::NoFile,
                    })
                });
            }

            Message::Exported(outcome) => {
                self.busy = false;
                match outcome {
                    Ok(notes) => self.tell(
                        fl!("settings-backup-exported"),
                        fl!("settings-backup-exported", "body"),
                        notes.iter().map(note).collect(),
                    ),
                    Err(why) => self.fail(fl!("settings-backup-exported", "failed"), &why),
                }
                return self.show();
            }

            Message::Import => {
                self.busy = true;
                return cosmic::task::future(async {
                    crate::app::Message::from(match ask_what_to_import().await {
                        Some(path) => Message::Opened(
                            blocking(move |dirs| {
                                let archive = wmde_settings_backup::open(dirs, stack(), &path)?;
                                let commands = archive.new_commands(dirs)?;
                                Ok(Arc::new(Incoming { archive, commands }))
                            })
                            .await,
                        ),
                        None => Message::NoFile,
                    })
                });
            }

            Message::Opened(outcome) => {
                self.busy = false;
                match outcome {
                    Ok(incoming) => self.dialog = Some(Dialog::Import(incoming)),
                    Err(why) => self.fail(fl!("settings-backup-import", "failed"), &why),
                }
                return self.show();
            }

            Message::Create => {
                self.busy = true;
                return run(|dirs| snapshots::create(dirs, stack()), Message::Created);
            }

            Message::Created(outcome) => {
                self.busy = false;
                match outcome {
                    Ok(notes) if notes.is_empty() => return load().map(Into::into),
                    Ok(notes) => self.tell(
                        fl!("settings-backup-snapshots", "created"),
                        fl!("settings-backup-snapshots", "incomplete"),
                        notes.iter().map(note).collect(),
                    ),
                    Err(why) => self.fail(fl!("settings-backup-snapshots", "create-failed"), &why),
                }
                return Task::batch([self.show(), load().map(Into::into)]);
            }

            Message::Restore(snapshot) => self.dialog = Some(Dialog::Restore(snapshot)),

            Message::Remove(snapshot) => self.dialog = Some(Dialog::Remove(snapshot)),

            Message::Removed(outcome) => {
                self.busy = false;
                self.dialog = None;
                if let Err(why) = outcome {
                    self.fail(fl!("settings-backup-remove", "failed"), &why);
                }
                return load().map(Into::into);
            }

            Message::Confirm { commands } => return self.confirm(commands),

            Message::Applied(outcome) => {
                self.busy = false;
                match outcome {
                    Ok(report) => {
                        let mut details: Vec<String> = report.notes.iter().map(note).collect();
                        if report.defaults {
                            details.push(fl!("settings-backup-applied", "defaults"));
                        }
                        self.dialog = Some(Dialog::Told {
                            title: fl!("settings-backup-applied"),
                            body: fl!("settings-backup-applied", "body"),
                            details,
                            failed: false,
                            replaced: true,
                        });
                    }
                    Err(why) => {
                        self.fail(fl!("settings-backup-applied", "failed"), &why);
                        // Going back wrote the settings too.
                        if let (Error::Undone(_) | Error::NotUndone { .. }, Some(dialog)) =
                            (&*why, &mut self.dialog)
                            && let Dialog::Told { replaced, .. } = dialog
                        {
                            *replaced = true;
                        }
                    }
                }
                return Task::batch([self.show(), load().map(Into::into)]);
            }

            Message::NoFile => self.busy = false,

            Message::CloseDialog => {
                if let Some(Dialog::Told { replaced: true, .. }) = self.dialog.take() {
                    start_over();
                }
            }
        }

        Task::none()
    }

    /// Does what the open dialog asks about. The dialog stays, with its buttons off, so that no
    /// other page changes a setting meanwhile.
    fn confirm(&mut self, commands: bool) -> Task<crate::app::Message> {
        if self.busy {
            return Task::none();
        }
        let task = match &self.dialog {
            Some(Dialog::Import(incoming)) => {
                let incoming = Arc::clone(incoming);
                cosmic::task::future(async move {
                    let monitors = monitors().await;
                    let outcome = blocking(move |dirs| {
                        let refused: &[Command] = if commands { &[] } else { &incoming.commands };
                        wmde_settings_backup::import(
                            dirs,
                            stack(),
                            &incoming.archive,
                            &Machine::new(monitors),
                            refused,
                        )
                    })
                    .await;
                    crate::app::Message::from(Message::Applied(outcome))
                })
            }
            Some(Dialog::Restore(snapshot)) => {
                let path = snapshot.path.clone();
                run(
                    move |dirs| snapshots::restore(dirs, stack(), &path),
                    Message::Applied,
                )
            }
            Some(Dialog::Remove(snapshot)) => {
                let snapshot = snapshot.clone();
                run(move |_| snapshots::remove(&snapshot), Message::Removed)
            }
            Some(Dialog::Told { .. }) | None => return Task::none(),
        };
        self.busy = true;
        task
    }

    fn tell(&mut self, title: String, body: String, details: Vec<String>) {
        self.dialog = Some(Dialog::Told {
            title,
            body,
            details,
            failed: false,
            replaced: false,
        });
    }

    fn fail(&mut self, title: String, why: &Error) {
        tracing::error!(%why, "{title}");
        self.dialog = Some(Dialog::Told {
            title,
            body: reason(why),
            details: Vec::new(),
            failed: true,
            replaced: false,
        });
    }

    /// Comes back to this page, the only one that shows its dialog.
    fn show(&self) -> Task<crate::app::Message> {
        cosmic::task::message(crate::app::Message::Page(self.entity))
    }
}

/// Undoes an import the program did not live to finish. Called before any page reads its
/// settings.
pub fn recover() {
    let Some(dirs) = Dirs::current() else {
        return;
    };
    let now = wmde_settings_backup::recover(&dirs, stack()).map(|undone| {
        if let Err(why) = &undone {
            tracing::error!(%why, "failed to undo an unfinished import");
        } else {
            tracing::warn!("an unfinished import was undone");
        }
        undone.is_ok()
    });
    if let Some(undone) = now.or_else(|| wmde_settings_backup::news(&dirs)) {
        _ = RECOVERED.set(undone);
    }
}

/// The page is on the screen, and says what [`recover`] did for as long as this program runs. The
/// next start does not repeat it.
pub fn seen() {
    if RECOVERED.get().is_some()
        && let Some(dirs) = Dirs::current()
    {
        wmde_settings_backup::told(&dirs);
    }
}

/// Starts this program again in its own place. The pages read the settings once and write back
/// what they hold, so with what they read before an import they would undo parts of it.
fn start_over() {
    use std::os::unix::process::CommandExt;

    let program = std::env::args_os()
        .next()
        .unwrap_or_else(|| "wmde-settings".into());
    let why = std::process::Command::new(program).arg("system").exec();
    tracing::error!(%why, "failed to start again after an import");
}

/// The version of WMDE, which this crate has as its own.
fn stack() -> Version {
    env!("CARGO_PKG_VERSION")
        .parse()
        .expect("the version of the stack is three numbers")
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce(&Dirs) -> Result<T, Error> + Send + 'static,
) -> Outcome<T> {
    tokio::task::spawn_blocking(move || {
        let dirs = Dirs::current().ok_or_else(|| {
            let why = std::io::Error::new(std::io::ErrorKind::NotFound, "HOME is not set");
            Error::Io(PathBuf::from("~"), why)
        })?;
        work(&dirs)
    })
    .await
    .unwrap_or_else(|why| {
        Err(Error::Io(
            PathBuf::new(),
            std::io::Error::other(why.to_string()),
        ))
    })
    .map_err(Arc::new)
}

fn run<T: Send + 'static>(
    work: impl FnOnce(&Dirs) -> Result<T, Error> + Send + 'static,
    done: impl FnOnce(Outcome<T>) -> Message + Send + 'static,
) -> Task<crate::app::Message> {
    cosmic::task::future(async move { crate::app::Message::from(done(blocking(work).await)) })
}

fn load() -> Task<Message> {
    cosmic::task::future(async { Message::Loaded(blocking(snapshots::list).await) })
}

/// The names of the connected monitors. Without them every panel goes to all monitors.
async fn monitors() -> Vec<String> {
    match cosmic_randr_shell::list().await {
        Ok(list) => list.outputs.values().map(|one| one.name.clone()).collect(),
        Err(why) => {
            tracing::error!(?why, "failed to list the monitors");
            Vec::new()
        }
    }
}

async fn ask_where_to_export() -> Option<PathBuf> {
    let today = jiff::ZonedDateTime::now().date();
    let chosen = file_chooser::save::Dialog::new()
        .modal(true)
        .title(fl!("settings-backup-file", "export-title"))
        .file_name(format!("wmde-settings-{today}.zip"))
        .save_file()
        .await;
    match chosen {
        Ok(file) => file.url().and_then(local_path),
        Err(file_chooser::Error::Cancelled) => None,
        Err(why) => {
            tracing::error!(?why, "failed to select a file to export the settings to");
            None
        }
    }
}

async fn ask_what_to_import() -> Option<PathBuf> {
    let chosen = file_chooser::open::Dialog::new()
        .modal(true)
        .title(fl!("settings-backup-file", "import-title"))
        .filter(FileFilter::new(&fl!("settings-backup-file")).glob("*.zip"))
        .open_file()
        .await;
    match chosen {
        Ok(file) => local_path(file.url()),
        Err(file_chooser::Error::Cancelled) => None,
        Err(why) => {
            tracing::error!(?why, "failed to select a file with settings");
            None
        }
    }
}

fn local_path(url: &url::Url) -> Option<PathBuf> {
    let path = (url.scheme() == "file")
        .then(|| url.to_file_path().ok())
        .flatten();
    if path.is_none() {
        tracing::error!(%url, "not a file on this computer");
    }
    path
}

/// The time of an archive as the user reads time.
fn when(created: &str) -> String {
    created
        .parse()
        .map(format_moment)
        .ok()
        .filter(|date| !date.is_empty())
        .unwrap_or_else(|| shown(created))
}

/// Why something failed, as far as the user can do something about it. The rest is in the log.
fn reason(why: &Error) -> String {
    use std::io::ErrorKind;

    match why {
        Error::Newer(version) => {
            fl!("settings-backup-error", "newer", version = shown(version))
        }
        Error::NotSettings => fl!("settings-backup-error", "not-settings"),
        Error::Damaged(_) => fl!("settings-backup-error", "damaged"),
        Error::TooMuch(_) => fl!("settings-backup-error", "too-much"),
        Error::Busy => fl!("settings-backup-error", "busy"),
        Error::Undone(_) => fl!("settings-backup-error", "undone"),
        Error::NotUndone { .. } => fl!("settings-backup-error", "not-undone"),
        Error::Io(_, why) => match why.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => {
                fl!("settings-backup-error", "no-room")
            }
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
                fl!("settings-backup-error", "no-access")
            }
            _ => fl!("settings-backup-error", "system"),
        },
        Error::Config(_) => fl!("settings-backup-error", "system"),
    }
}

fn note(note: &Note) -> String {
    let path = |path: &Path| shown(&path.to_string_lossy());
    match note {
        Note::UnreadableKey { id, key } => fl!(
            "settings-backup-note",
            "unreadable",
            key = shown(&format!("{id}/{key}"))
        ),
        Note::UntouchedKey { id, key } => fl!(
            "settings-backup-note",
            "untouched",
            key = shown(&format!("{id}/{key}"))
        ),
        Note::ExcludedKey { id, key } => fl!(
            "settings-backup-note",
            "excluded",
            key = shown(&format!("{id}/{key}"))
        ),
        Note::PictureNotCarried(picture) => {
            fl!("settings-backup-note", "picture", path = path(picture))
        }
        Note::PasswordsRemoved(_) => fl!("settings-backup-note", "passwords"),
        Note::MissingApplet(name) => fl!("settings-backup-note", "applet", name = shown(name)),
        Note::MissingIconTheme(name) => fl!("settings-backup-note", "icons", name = shown(name)),
        Note::MissingCursorTheme(name) => {
            fl!("settings-backup-note", "cursor", name = shown(name))
        }
        Note::MissingFont(name) => fl!("settings-backup-note", "font", name = shown(name)),
        Note::MissingMonitor(name) => fl!("settings-backup-note", "monitor", name = shown(name)),
        Note::MissingWallpaper(picture) => {
            fl!("settings-backup-note", "wallpaper", path = path(picture))
        }
    }
}

/// What a command runs on.
fn trigger(trigger: &Trigger) -> String {
    match trigger {
        Trigger::Shortcut(binding) => keys::label(binding),
        Trigger::System(action) => localize_action(&Action::System(action.clone())),
        Trigger::FileAction(name) => {
            fl!("settings-backup-command", "file-action", name = shown(name))
        }
        Trigger::Terminal(name) => fl!("settings-backup-command", "terminal", name = shown(name)),
        Trigger::KeyCapture => fl!("settings-backup-command", "key-capture"),
    }
}

fn command_list(commands: &[Command]) -> Element<'_, Message> {
    let spacing = cosmic::theme::spacing();
    let rows = commands.iter().map(|command| {
        widget::column::with_capacity(2)
            .push(text::body(trigger(&command.trigger)).wrapping(Wrapping::WordOrGlyph))
            // A word longer than the line would be cut at its edge, with no sign of the rest.
            .push(text::monotext(shown(&command.text)).wrapping(Wrapping::WordOrGlyph))
            .width(Length::Fill)
            .into()
    });
    widget::column::with_capacity(2)
        .push(text::body(fl!("settings-backup-import", "commands")))
        .push(scrolled(
            widget::column::with_children(rows)
                .spacing(spacing.space_xs)
                .into(),
        ))
        .spacing(spacing.space_xs)
        .into()
}

fn detail_list(details: &[String]) -> Element<'_, Message> {
    scrolled(
        widget::column::with_children(details.iter().map(|detail| {
            text::caption(detail.as_str())
                .wrapping(Wrapping::WordOrGlyph)
                .width(Length::Fill)
                .into()
        }))
        .spacing(cosmic::theme::spacing().space_xxs)
        .into(),
    )
}

fn scrolled(list: Element<'_, Message>) -> Element<'_, Message> {
    widget::container(list)
        // The scroll bar does not cover the text.
        .padding([0, cosmic::theme::spacing().space_s, 0, 0])
        .width(Length::Fill)
        .apply(widget::scrollable)
        .apply(widget::container)
        .max_height(LIST_HEIGHT)
        .into()
}

fn file_section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        file_desc = fl!("settings-backup-file", "desc");
        personal = fl!("settings-backup-file", "personal");
        export = fl!("settings-backup-file", "export");
        import = fl!("settings-backup-file", "import");
    });

    Section::default()
        .title(fl!("settings-backup-file"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let spacing = cosmic::theme::spacing();
            let ready = |message: Message| (!page.busy).then_some(message);
            let buttons = widget::row::with_capacity(2)
                .push(
                    button::standard(&descriptions[export]).on_press_maybe(ready(Message::Export)),
                )
                .push(
                    button::standard(&descriptions[import]).on_press_maybe(ready(Message::Import)),
                )
                .spacing(spacing.space_xxs);

            settings::section()
                .title(&section.title)
                .add(settings::item_row(vec![
                    widget::column::with_capacity(2)
                        .push(text::body(&descriptions[file_desc]))
                        .push(text::caption(&descriptions[personal]))
                        .spacing(spacing.space_xxs)
                        .width(Length::Fill)
                        .into(),
                ]))
                .add(settings::item_row(vec![buttons.into()]))
                .apply(Element::from)
                .map(Into::into)
        })
}

fn snapshots_section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        title = fl!("settings-backup-snapshots");
        none = fl!("settings-backup-snapshots", "none");
        create = fl!("settings-backup-snapshots", "create");
        restore = fl!("settings-backup-snapshots", "restore");
        by_user = fl!("settings-backup-snapshots", "by-user");
        automatic = fl!("settings-backup-snapshots", "automatic");
        recovered = fl!("settings-backup-snapshots", "recovered");
        not_recovered = fl!("settings-backup-snapshots", "not-recovered");
        remove = fl!("remove");
    });

    Section::default()
        .title(fl!("settings-backup-snapshots"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let spacing = cosmic::theme::spacing();
            let ready = |message: Message| (!page.busy).then_some(message);
            let mut list = settings::section().title(&*descriptions[title]);

            if let Some(undone) = RECOVERED.get() {
                let told = if *undone { recovered } else { not_recovered };
                list = list.add(settings::item_row(vec![
                    text::body(&descriptions[told]).width(Length::Fill).into(),
                ]));
            }
            if page.snapshots.is_empty() {
                list = list.add(settings::item_row(vec![
                    text::body(&descriptions[none]).into(),
                ]));
            }
            for snapshot in &page.snapshots {
                let kind = if snapshot.kind == Kind::BeforeImport {
                    automatic
                } else {
                    by_user
                };
                let controls = widget::row::with_capacity(2)
                    .push(
                        button::standard(&descriptions[restore])
                            .on_press_maybe(ready(Message::Restore(snapshot.clone()))),
                    )
                    .push(widget::tooltip(
                        button::icon(icon::from_name("edit-delete-symbolic"))
                            .on_press_maybe(ready(Message::Remove(snapshot.clone()))),
                        text::body(&descriptions[remove]),
                        widget::tooltip::Position::Top,
                    ))
                    .align_y(Alignment::Center)
                    .spacing(spacing.space_xxs);
                list = list.add(
                    settings::item::builder(when(&snapshot.created))
                        .description(&descriptions[kind])
                        .control(controls),
                );
            }

            list.add(button::standard(&descriptions[create]).on_press_maybe(ready(Message::Create)))
                .apply(Element::from)
                .map(Into::into)
        })
}
