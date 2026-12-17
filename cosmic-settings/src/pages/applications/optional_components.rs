// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: Applications > Optional components ("Додаткові компоненти").
//!
//! A short curated list of programs and system parts, installed or removed in one click.
//! Each component is a meta-package `wmde-component-<id>`; a checked box means it is
//! installed. The descriptions come from the `wmde-components` package. The root helper
//! `wmde-pkg-helper` does the work through pkexec. Both share the
//! `wmde-optional-components` crate.
//!
//! Arch does not support partial upgrades. The page asks `checkupdates` (no root, the
//! system database untouched) and refuses to install while updates are pending; the helper
//! then installs with `-Syu`, which on an up-to-date system only refreshes the database.
//! Removing stays possible while updates are pending: it needs no fresh database.

use cosmic::Task;
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, button, icon, settings, text};
use cosmic_settings_page::{self as page, Section, section};
use slotmap::SlotMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;
use wmde_optional_components::{self as components, After, Component, Finished, after_of, resolve};

/// Category ids in the order the page lists them. Anything else goes last, as "Other".
const CATEGORIES: [&str; 9] = [
    "system",
    "browsers",
    "office",
    "messengers",
    "graphics",
    "media",
    "3d",
    "network",
    "games",
];

/// How many lines of the helper's output an error shows.
const ERROR_LINES: usize = 15;

/// A transaction that ended this recently, with no Settings watching it (the window was
/// closed meanwhile), is reported when the page opens.
const FRESH_RESULT: Duration = Duration::from_mins(15);

/// How often the page looks whether a transaction it did not start has ended.
const WATCH_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub enum Message {
    Loaded(Box<Loaded>),
    Updates(Updates),
    CheckUpdates,
    UpdateSystem,
    Toggle(String, bool),
    Apply,
    Applied(Outcome),
    /// On entry: is a transaction running (started by an earlier Settings), and how did the
    /// last one end if it is fresh and not shown yet.
    Probed(bool, Option<Outcome>),
    /// The transaction someone else started has ended.
    Recovered(Outcome),
}

impl From<Message> for crate::app::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::OptionalComponents(message).into()
    }
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::OptionalComponents(message)
    }
}

/// What the disk says: the descriptions and which components are installed.
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    components: Vec<Component>,
    installed: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Updates {
    #[default]
    Checking,
    UpToDate,
    Pending(usize),
    Failed,
}

#[derive(Clone, Debug)]
pub enum Outcome {
    Done(Option<After>),
    /// The password dialog was dismissed: nothing to report.
    Cancelled,
    NotAuthorized,
    Busy,
    Failed(String),
}

// The flags are independent facts (loaded, a check running, an own apply, a foreign one),
// not a state machine squeezed into booleans.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default)]
pub struct Page {
    entity: page::Entity,
    on_enter_handle: Option<cosmic::iced::task::Handle>,
    languages: Vec<String>,
    loaded: bool,
    components: Vec<Component>,
    installed: BTreeSet<String>,
    /// What the boxes show; differs from `installed` until "Apply".
    wanted: BTreeSet<String>,
    updates: Updates,
    /// A `checkupdates` run is in flight. It is never aborted: a killed run leaves its
    /// temporary database locked, and a second run beside it fails on that lock.
    checking: bool,
    /// This page's own pkexec call is running.
    applying: bool,
    /// A transaction this Settings did not start is running (the window was reopened).
    watching: bool,
    outcome: Option<Outcome>,
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn info(&self) -> page::Info {
        page::Info::new("optional-components", "system-software-install-symbolic")
            .title(fl!("optional-components"))
            .description(fl!("optional-components", "desc"))
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![sections.insert(status()), sections.insert(list())])
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        // A transaction in flight owns the state, and its end reloads the list.
        if self.busy() {
            return Task::none();
        }

        self.languages = freedesktop_desktop_entry::get_languages_from_env();

        // Search can enter the page as well, so this work is abortable and its blocking part
        // goes to the blocking pool. A second entry replaces the first one's work.
        if let Some(handle) = self.on_enter_handle.take() {
            handle.abort();
        }
        let (task, handle) = Task::batch([load(), probe(self.outcome.is_none())]).abortable();
        self.on_enter_handle = Some(handle);

        Task::batch([task, self.start_check()])
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        if let Some(handle) = self.on_enter_handle.take() {
            handle.abort();
        }

        Task::none()
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> Task<crate::app::Message> {
        match message {
            Message::Loaded(loaded) => {
                let Loaded {
                    mut components,
                    installed,
                } = *loaded;
                let languages = &self.languages;
                components.sort_by_cached_key(|c| {
                    (
                        category_rank(&c.category),
                        resolve(&c.name, languages).to_lowercase(),
                    )
                });

                // Keep what the user has already changed and not applied; follow the disk for
                // everything else.
                let checked: BTreeSet<String> =
                    self.wanted.difference(&self.installed).cloned().collect();
                let unchecked: BTreeSet<String> =
                    self.installed.difference(&self.wanted).cloned().collect();
                self.wanted = installed
                    .union(&checked)
                    .filter(|id| !unchecked.contains(*id))
                    .filter(|id| components.iter().any(|c| &c.id == *id))
                    .cloned()
                    .collect();

                self.components = components;
                self.installed = installed;
                self.loaded = true;
            }

            Message::Updates(updates) => {
                self.checking = false;
                self.updates = updates;
            }

            Message::CheckUpdates => return self.start_check().map(Into::into),

            Message::UpdateSystem => {
                // The terminal shows pacman's questions and takes the password itself;
                // "Check again" picks up the result.
                // The terminal closes with its program, so the shell waits for Enter: pacman's
                // last words stay readable.
                let executable = cosmic_launch::CustomExecutable::new(
                    "fun.wmde.term".to_owned(),
                    format!(
                        "wmde-term -e bash -c \"sudo pacman -Syu; echo; read -r -p '{}' _\"",
                        shell_safe(&fl!("optional-components", "press-enter"))
                    ),
                );
                return cosmic::task::future(async move {
                    if let Err(why) = cosmic_launch::Launcher::new(&executable)
                        .spawn_detached(&[] as &[&str])
                        .await
                    {
                        tracing::error!(?why, "failed to open the terminal for the system update");
                    }
                    crate::app::Message::None
                });
            }

            Message::Toggle(id, on) => {
                if on {
                    self.wanted.insert(id);
                } else {
                    self.wanted.remove(&id);
                }
            }

            Message::Apply => {
                let install: Vec<String> =
                    self.wanted.difference(&self.installed).cloned().collect();
                let remove: Vec<String> =
                    self.installed.difference(&self.wanted).cloned().collect();

                if !self.can_apply(&install, &remove) {
                    return Task::none();
                }

                let after = after_of(
                    self.components
                        .iter()
                        .filter(|c| install.contains(&c.id))
                        .filter_map(|c| c.after),
                );

                self.applying = true;
                self.outcome = None;
                return cosmic::task::future(async move {
                    let outcome = run_helper(remove, install, after).await;
                    crate::app::Message::from(Message::Applied(outcome))
                });
            }

            Message::Applied(outcome) => {
                self.applying = false;
                self.outcome = Some(outcome);
                // Whatever happened, the boxes have to show what is installed now, without
                // the choices that were just applied (or failed).
                self.wanted.clone_from(&self.installed);
                return load().map(Into::into);
            }

            Message::Probed(running, last) => {
                if running {
                    self.watching = true;
                    return watch().map(Into::into);
                }
                if let Some(last) = last {
                    self.outcome = Some(last);
                }
            }

            Message::Recovered(outcome) => {
                self.watching = false;
                self.outcome = Some(outcome);
                self.wanted.clone_from(&self.installed);
                return load().map(Into::into);
            }
        }

        Task::none()
    }

    /// Start `checkupdates` unless one is already running.
    fn start_check(&mut self) -> Task<crate::pages::Message> {
        if self.checking {
            return Task::none();
        }
        self.checking = true;
        self.updates = Updates::Checking;
        check_updates()
    }

    fn busy(&self) -> bool {
        self.applying || self.watching
    }

    fn can_apply(&self, install: &[String], remove: &[String]) -> bool {
        !self.busy()
            && (!install.is_empty() || !remove.is_empty())
            && (install.is_empty() || self.updates == Updates::UpToDate)
    }

    fn pending_changes(&self) -> (usize, usize) {
        (
            self.wanted.difference(&self.installed).count(),
            self.installed.difference(&self.wanted).count(),
        )
    }
}

/// A translated prompt goes inside '...' inside "..." of an Exec line: drop every character
/// that would end either quote or reach the shell, so a translation cannot break the button.
fn shell_safe(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\' | '$' | '`'))
        .collect()
}

fn category_rank(category: &str) -> usize {
    CATEGORIES
        .iter()
        .position(|known| *known == category)
        .unwrap_or(CATEGORIES.len())
}

impl Loaded {
    fn read() -> Self {
        // Only the directory the root helper reads. Anything else on the XDG path (a
        // user-writable Flatpak export, /usr/local) could show a box the helper refuses.
        let mut found = Vec::new();
        for result in components::load_dir(Path::new(components::SYSTEM_DIR)) {
            match result {
                Ok(component) => found.push(component),
                Err((path, err)) => {
                    tracing::warn!(?path, %err, "skipping an optional component description");
                }
            }
        }

        let installed = match components::installed_names(Path::new(components::LOCAL_DB)) {
            Ok(names) => components::installed_components(&names),
            Err(err) => {
                tracing::error!(%err, "cannot read the pacman database");
                BTreeSet::new()
            }
        };

        Self {
            components: found,
            installed,
        }
    }
}

fn load() -> Task<crate::pages::Message> {
    Task::future(async move {
        let loaded = tokio::task::spawn_blocking(Loaded::read)
            .await
            .unwrap_or_default();
        Message::Loaded(Box::new(loaded)).into()
    })
}

fn check_updates() -> Task<crate::pages::Message> {
    Task::future(async move { Message::Updates(pending_updates().await).into() })
}

/// What `checkupdates` says. Also asked by the VPN dialog before it installs a plugin: the
/// helper installs with `-Syu`, so pending updates would go in along with it.
pub(crate) async fn pending_updates() -> Updates {
    match tokio::process::Command::new("checkupdates").output().await {
        // 0: updates listed on stdout, 2: none, anything else: it could not tell.
        Ok(output) => match output.status.code() {
            Some(0) => match String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
            {
                0 => Updates::UpToDate,
                count => Updates::Pending(count),
            },
            Some(2) => Updates::UpToDate,
            _ => {
                tracing::warn!(
                    status = %output.status,
                    stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                    "checkupdates failed"
                );
                Updates::Failed
            }
        },
        Err(err) => {
            tracing::error!(%err, "cannot run checkupdates");
            Updates::Failed
        }
    }
}

fn apply_running() -> bool {
    std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", &components::unit(components::APPLY)])
        .status()
        .is_ok_and(|status| status.success())
}

/// How the last transaction ended, from `/run/wmde/apply.result` and the log next to it. No
/// result after the unit ended means it was killed before it could write one.
fn read_outcome() -> Outcome {
    let tail = || {
        let log =
            std::fs::read_to_string(components::log_path(components::APPLY)).unwrap_or_default();
        let lines: Vec<&str> = log.trim().lines().collect();
        lines[lines.len().saturating_sub(ERROR_LINES)..].join("\n")
    };

    match std::fs::read_to_string(components::result_path(components::APPLY))
        .ok()
        .and_then(|text| Finished::parse(&text))
    {
        Some(Finished { exit, after }) if exit == components::exit::OK => Outcome::Done(after),
        Some(Finished { exit, .. }) if exit == components::exit::BUSY => Outcome::Busy,
        _ => Outcome::Failed(tail()),
    }
}

/// On entry: a running transaction, or a fresh result nobody saw.
fn probe(want_last: bool) -> Task<crate::pages::Message> {
    Task::future(async move {
        let (running, last) = tokio::task::spawn_blocking(move || {
            if apply_running() {
                return (true, None);
            }
            let fresh = want_last
                && std::fs::metadata(components::result_path(components::APPLY))
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age < FRESH_RESULT);
            (false, fresh.then(read_outcome))
        })
        .await
        .unwrap_or((false, None));
        Message::Probed(running, last).into()
    })
}

/// Wait for a transaction this Settings did not start. A blocking-pool thread polls
/// `systemctl` until the unit is gone; it ends with the transaction even if the page is
/// left.
fn watch() -> Task<crate::pages::Message> {
    Task::future(async move {
        let outcome = tokio::task::spawn_blocking(|| {
            while apply_running() {
                std::thread::sleep(WATCH_EVERY);
            }
            read_outcome()
        })
        .await
        .unwrap_or_else(|err| Outcome::Failed(err.to_string()));
        Message::Recovered(outcome).into()
    })
}

/// Also used by the VPN dialog to install a VPN plugin component.
pub(crate) async fn run_helper(
    remove: Vec<String>,
    install: Vec<String>,
    after: Option<After>,
) -> Outcome {
    // pkexec answers 127 for a missing program as for a refusal; say which it is.
    if !Path::new(components::HELPER_PATH).exists() {
        tracing::error!(
            path = components::HELPER_PATH,
            "the pacman helper is not installed"
        );
        return Outcome::Failed(format!("{} is not installed", components::HELPER_PATH));
    }

    let mut command = tokio::process::Command::new("pkexec");
    command.arg(components::HELPER_PATH).arg("apply");
    if !remove.is_empty() {
        command.arg("--remove").args(&remove);
    }
    if !install.is_empty() {
        command.arg("--install").args(&install);
    }

    let output = match command.output().await {
        Ok(output) => output,
        Err(err) => {
            tracing::error!(%err, "cannot run pkexec");
            return Outcome::Failed(err.to_string());
        }
    };

    match output.status.code() {
        Some(0) => Outcome::Done(after),
        // pkexec: 126 is a dismissed dialog, 127 a refusal or a missing helper.
        Some(126) => Outcome::Cancelled,
        Some(127) => Outcome::NotAuthorized,
        Some(code) if code == i32::from(components::exit::BUSY) => Outcome::Busy,
        _ => {
            // stderr: the helper's own words; stdout: the tail of the transaction log.
            let log = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stderr).trim(),
                String::from_utf8_lossy(&output.stdout).trim()
            );
            tracing::error!(status = %output.status, %log, "optional components: the helper failed");
            let lines: Vec<&str> = log.trim().lines().collect();
            Outcome::Failed(lines[lines.len().saturating_sub(ERROR_LINES)..].join("\n"))
        }
    }
}

// ------------------------------------------------------------------ status

fn status() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        checking = fl!("optional-components", "checking");
        update_system = fl!("optional-components", "update");
        check_again = fl!("optional-components", "check-again");
        check_failed = fl!("optional-components", "check-failed");
        applying = fl!("optional-components", "applying");
        apply_label = fl!("optional-components", "apply");
        done = fl!("optional-components", "done");
        relogin = fl!("optional-components", "relogin");
        reboot = fl!("optional-components", "reboot");
        busy = fl!("optional-components", "busy");
        failed = fl!("optional-components", "failed");
        not_authorized = fl!("optional-components", "not-authorized");
    });

    Section::default()
        .title(fl!("optional-components"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let desc = &section.descriptions;
            let cosmic::cosmic_theme::Spacing {
                space_xs, space_s, ..
            } = cosmic::theme::spacing();

            let mut view = widget::column::with_capacity(3).spacing(space_s);

            // What blocks or is happening right now.
            let notice: Option<crate::pages::Element<'_>> = if page.busy() {
                Some(with_spinner(&desc[applying]))
            } else {
                match page.updates {
                    Updates::Checking => Some(with_spinner(&desc[checking])),
                    Updates::UpToDate => None,
                    Updates::Pending(count) => Some(
                        widget::row::with_capacity(3)
                            .spacing(space_xs)
                            .align_y(Alignment::Center)
                            .push(
                                text::body(fl!("optional-components", "pending", count = count))
                                    .width(Length::Fill),
                            )
                            .push(
                                button::standard(&desc[check_again])
                                    .on_press(Message::CheckUpdates.into()),
                            )
                            .push(
                                button::suggested(&desc[update_system])
                                    .on_press(Message::UpdateSystem.into()),
                            )
                            .into(),
                    ),
                    Updates::Failed => Some(
                        widget::row::with_capacity(2)
                            .spacing(space_xs)
                            .align_y(Alignment::Center)
                            .push(text::body(&desc[check_failed]).width(Length::Fill))
                            .push(
                                button::standard(&desc[check_again])
                                    .on_press(Message::CheckUpdates.into()),
                            )
                            .into(),
                    ),
                }
            };
            if let Some(notice) = notice {
                view = view.push(settings::section().add(notice));
            }

            // How the last apply ended.
            let outcome: Option<crate::pages::Element<'_>> = match &page.outcome {
                None | Some(Outcome::Cancelled) => None,
                Some(Outcome::Done(after)) => {
                    let mut lines = widget::column::with_capacity(2).push(text::body(&desc[done]));
                    match after {
                        Some(After::Relogin) => lines = lines.push(text::body(&desc[relogin])),
                        Some(After::Reboot) => lines = lines.push(text::body(&desc[reboot])),
                        None => {}
                    }
                    Some(lines.into())
                }
                Some(Outcome::NotAuthorized) => Some(text::body(&desc[not_authorized]).into()),
                Some(Outcome::Busy) => Some(text::body(&desc[busy]).into()),
                Some(Outcome::Failed(log)) => Some(
                    widget::column::with_capacity(2)
                        .spacing(space_xs)
                        .push(text::body(&desc[failed]))
                        .push(text::monotext(log.as_str()))
                        .into(),
                ),
            };
            if let Some(outcome) = outcome {
                view = view.push(settings::section().add(outcome));
            }

            // The pending change and the button that makes it.
            let (to_install, to_remove) = page.pending_changes();
            let install: Vec<String> = page.wanted.difference(&page.installed).cloned().collect();
            let remove: Vec<String> = page.installed.difference(&page.wanted).cloned().collect();
            let mut apply_row = widget::row::with_capacity(2)
                .spacing(space_xs)
                .align_y(Alignment::Center);
            apply_row = if to_install + to_remove > 0 {
                apply_row.push(
                    text::body(fl!(
                        "optional-components",
                        "changes",
                        install = to_install,
                        remove = to_remove
                    ))
                    .width(Length::Fill),
                )
            } else {
                apply_row.push(widget::space::horizontal().width(Length::Fill))
            };
            apply_row = apply_row.push(
                button::suggested(&desc[apply_label]).on_press_maybe(
                    page.can_apply(&install, &remove)
                        .then_some(crate::pages::Message::from(Message::Apply)),
                ),
            );
            view = view.push(apply_row);

            view.into()
        })
}

fn with_spinner(label: &str) -> crate::pages::Element<'_> {
    let cosmic::cosmic_theme::Spacing { space_xs, .. } = cosmic::theme::spacing();

    widget::row::with_capacity(2)
        .spacing(space_xs)
        .align_y(Alignment::Center)
        .push(widget::progress_bar::indeterminate_circular().size(20.0))
        .push(text::body(label).width(Length::Fill))
        .into()
}

// ------------------------------------------------------------------ list

fn list() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        system = fl!("optional-components-category", "system");
        browsers = fl!("optional-components-category", "browsers");
        office = fl!("optional-components-category", "office");
        messengers = fl!("optional-components-category", "messengers");
        graphics = fl!("optional-components-category", "graphics");
        media = fl!("optional-components-category", "media");
        three_d = fl!("optional-components-category", "three-d");
        network = fl!("optional-components-category", "network");
        games = fl!("optional-components-category", "games");
        other = fl!("optional-components-category", "other");
        none = fl!("optional-components", "none");
    });

    // Same order as CATEGORIES, "Other" last.
    let labels = [
        system, browsers, office, messengers, graphics, media, three_d, network, games, other,
    ];

    Section::default()
        .title(fl!("optional-components", "list"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let desc = &section.descriptions;
            let cosmic::cosmic_theme::Spacing { space_xxs, .. } = cosmic::theme::spacing();

            let mut view = widget::column::with_capacity(2 * labels.len()).spacing(space_xxs);

            if page.loaded && page.components.is_empty() {
                return settings::section().add(text::body(&desc[none])).into();
            }

            for group in page
                .components
                .chunk_by(|a, b| category_rank(&a.category) == category_rank(&b.category))
            {
                let rank = category_rank(&group[0].category);
                view = view.push(text::heading(&desc[labels[rank]]));

                let mut rows = settings::section();
                for component in group {
                    rows = rows.add(component_row(page, component));
                }
                view = view.push(rows);
            }

            view.into()
        })
}

fn component_row<'a>(page: &'a Page, component: &'a Component) -> crate::pages::Element<'a> {
    let cosmic::cosmic_theme::Spacing { space_s, .. } = cosmic::theme::spacing();

    let installed = page.installed.contains(&component.id);
    // An installed component can always be unchecked; a new one only on an up-to-date
    // system.
    let enabled = !page.busy() && (installed || page.updates == Updates::UpToDate);

    let name = resolve(&component.name, &page.languages);
    let description = resolve(&component.description, &page.languages);
    let icon_name = if component.icon.is_empty() {
        "package-x-generic"
    } else {
        component.icon.as_str()
    };

    let mut texts = widget::column::with_capacity(2).push(text::body(name));
    if !description.is_empty() {
        texts = texts.push(text::caption(description));
    }

    let id = component.id.clone();
    let checkbox = widget::checkbox(page.wanted.contains(&component.id)).on_toggle_maybe(
        enabled.then_some(move |on| crate::pages::Message::from(Message::Toggle(id.clone(), on))),
    );

    widget::row::with_capacity(3)
        .spacing(space_s)
        .align_y(Alignment::Center)
        .push(icon::from_name(icon_name).size(32))
        .push(texts.width(Length::Fill))
        .push(checkbox)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_cannot_break_the_terminal_command() {
        assert_eq!(shell_safe("Натисніть Enter."), "Натисніть Enter.");
        assert_eq!(
            shell_safe(r#"Press 'Enter' "now" $HOME `x` \"#),
            "Press Enter now HOME x "
        );
    }

    #[test]
    fn unknown_categories_go_last() {
        assert_eq!(category_rank("system"), 0);
        assert_eq!(category_rank("games"), CATEGORIES.len() - 1);
        assert_eq!(category_rank("spaceships"), CATEGORIES.len());
    }

    #[test]
    fn installing_waits_for_an_up_to_date_system_removing_does_not() {
        let mut page = Page::default();
        let one = vec!["gimp".to_owned()];

        page.updates = Updates::Pending(3);
        assert!(!page.can_apply(&one, &[]));
        assert!(page.can_apply(&[], &one));

        page.updates = Updates::UpToDate;
        assert!(page.can_apply(&one, &[]));
        assert!(!page.can_apply(&[], &[]));

        page.applying = true;
        assert!(!page.can_apply(&one, &[]));

        page.applying = false;
        page.watching = true;
        assert!(!page.can_apply(&[], &one));
    }
}
