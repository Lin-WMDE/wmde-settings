// SPDX-License-Identifier: GPL-3.0-only

//! What a custom shortcut can be bound to, gathered from installed applications.
//!
//! An application declares its global actions in its desktop entry, the way the
//! specification already provides for: the `Exec` of the entry itself launches it,
//! and every `[Desktop Action]` group is one more thing it can be asked to do. That
//! costs an application nothing to opt into and third-party ones are already in,
//! which is why no format of our own is involved.
//!
//! The command that ends up stored is an ordinary shell command - the compositor
//! runs it through `/bin/sh -c` - so field codes have to go: nothing is going to
//! substitute a file list for `%U` at the time a key is pressed.

use cosmic::desktop::fde::IconSource;
use cosmic::desktop::load_applications;
use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    /// The names of installed applications and of their actions by command, once a list needs
    /// one. A thread of its own in every test.
    static NAMES: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
}

/// One line of the picker: a thing a key combination can be bound to.
#[derive(Clone, Debug)]
pub struct Entry {
    /// What to call it.
    pub name: String,
    /// The application it belongs to, for an action that is not the application
    /// itself. Two applications may well both declare "New Window".
    pub application: Option<String>,
    pub icon: IconSource,
    /// The command stored in the shortcut.
    pub command: String,
    /// Lower-cased name and application, for matching against a search.
    haystack: String,
}

impl Entry {
    fn new(name: String, application: Option<String>, icon: IconSource, command: String) -> Self {
        let mut haystack = name.to_lowercase();
        if let Some(application) = &application {
            haystack.push(' ');
            haystack.push_str(&application.to_lowercase());
        }

        Self {
            name,
            application,
            icon,
            command,
            haystack,
        }
    }

    /// Whether a lower-cased search string matches this entry.
    #[must_use]
    pub fn matches(&self, search: &str) -> bool {
        search
            .split_whitespace()
            .all(|word| self.haystack.contains(word))
    }
}

/// Everything installed that can be launched, plus every action those declare.
///
/// Reads the disk, so call it when a picker opens rather than on every view.
#[must_use]
pub fn load(locales: &[String]) -> Vec<Entry> {
    let terminal = in_terminal();
    let mut entries = Vec::new();

    for app in load_applications(locales, false, None) {
        let icon = app.icon.clone();

        if let Some(command) = command(app.exec.as_deref(), app.terminal, &terminal) {
            entries.push(Entry::new(app.name.clone(), None, icon.clone(), command));
        }

        for action in &app.desktop_actions {
            let Some(command) = command(Some(&action.exec), app.terminal, &terminal) else {
                continue;
            };
            entries.push(Entry::new(
                action.name.clone(),
                Some(app.name.clone()),
                icon.clone(),
                command,
            ));
        }
    }

    entries.sort_by(|a, b| {
        // An application before its own actions, applications alphabetically.
        let a_key = (
            a.application.as_deref().unwrap_or(&a.name),
            a.application.is_some(),
            &a.name,
        );
        let b_key = (
            b.application.as_deref().unwrap_or(&b.name),
            b.application.is_some(),
            &b.name,
        );
        a_key.cmp(&b_key)
    });

    entries
}

/// What a command is called: as in the picker, or by a string of ours where no application
/// declares it. Only for showing, a shortcut keeps the command.
///
/// Reads the disk once, until [`forget_names`].
#[must_use]
pub fn name(command: &str) -> Option<String> {
    let declared = NAMES.with_borrow_mut(|names| {
        names
            .get_or_insert_with(|| {
                let languages = cosmic::desktop::fde::get_languages_from_env();
                by_command(load(&languages))
            })
            .get(command)
            .cloned()
    });

    declared.or_else(|| {
        Some(match command {
            "wmde-screenshot window" => fl!("screenshot-command", "window"),
            "wmde-screenshot full" => fl!("screenshot-command", "full"),
            "wmde-screenshot screen" => fl!("screenshot-command", "screen"),
            _ => return None,
        })
    })
}

/// Lets [`name`] see what has been installed since.
pub fn forget_names() {
    NAMES.set(None);
}

/// The first of the entries with the same command gives it the name.
fn by_command(entries: Vec<Entry>) -> HashMap<String, String> {
    let mut names = HashMap::with_capacity(entries.len());
    for entry in entries {
        names.entry(entry.command).or_insert(entry.name);
    }
    names
}

/// Names for a test instead of those on the disk.
#[cfg(test)]
pub fn set_names(names: &[(&str, &str)]) {
    let names = names.iter().map(|(command, name)| {
        let (command, name) = (*command, *name);
        (command.to_owned(), name.to_owned())
    });
    NAMES.set(Some(names.collect()));
}

/// The command of an application or of its action. `Terminal` is a key of the whole entry, so
/// for a terminal application `terminal` goes before both.
fn command(exec: Option<&str>, in_terminal: bool, terminal: &str) -> Option<String> {
    let exec = strip_field_codes(exec?);
    if exec.is_empty() {
        return None;
    }

    Some(if in_terminal {
        format!("{terminal} {exec}")
    } else {
        exec
    })
}

/// What runs the command after it in a terminal.
///
/// A shortcut keeps this for good, so it must not name a terminal: `xdg-terminal-exec` finds
/// the default one when the key is pressed. Without it, the terminal of the moment.
fn in_terminal() -> String {
    const EXEC: &str = "xdg-terminal-exec";
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|dir| dir.join(EXEC).is_file()) {
        return EXEC.to_owned();
    }
    format!("{} -e", terminal_command())
}

/// What the desktop opens when something asks for a terminal.
fn terminal_command() -> String {
    cosmic_settings_config::shortcuts::context()
        .ok()
        .and_then(|config| {
            cosmic_settings_config::shortcuts::system_actions(&config)
                .get(&cosmic_settings_config::shortcuts::action::System::Terminal)
                .cloned()
        })
        .unwrap_or_else(|| String::from("wmde-term"))
}

/// Drops the desktop entry field codes from a command line.
///
/// `%U` and its siblings stand for the files or urls an application was opened
/// with. A shortcut opens it with nothing, and the compositor passes the string to
/// a shell verbatim, so a surviving code would arrive as a literal argument.
#[must_use]
pub fn strip_field_codes(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|token| !is_field_code(token))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_field_code(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next() == Some('%')
        && chars
            .next()
            .is_some_and(|code| "fFuUdDnNickvm".contains(code))
        && chars.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_codes_are_dropped_and_the_rest_survives() {
        assert_eq!(strip_field_codes("wmde-files %U"), "wmde-files");
        assert_eq!(
            strip_field_codes("wmde-files --trash"),
            "wmde-files --trash"
        );
        assert_eq!(
            strip_field_codes("firefox --private-window %u"),
            "firefox --private-window"
        );
        // Only a whole token is a field code.
        assert_eq!(strip_field_codes("run %d100"), "run %d100");
        assert_eq!(strip_field_codes("run 100%"), "run 100%");
    }

    #[test]
    fn only_a_terminal_application_is_run_in_a_terminal() {
        let exec = Some("htop --tree %U");
        assert_eq!(
            command(exec, true, "xdg-terminal-exec").as_deref(),
            Some("xdg-terminal-exec htop --tree")
        );
        assert_eq!(
            command(exec, true, "wmde-term -e").as_deref(),
            Some("wmde-term -e htop --tree")
        );
        assert_eq!(
            command(exec, false, "xdg-terminal-exec").as_deref(),
            Some("htop --tree")
        );
        assert_eq!(command(Some("%U"), true, "xdg-terminal-exec"), None);
    }

    #[test]
    fn a_command_is_called_as_its_first_entry() {
        let entry = |name: &str, command: &str| {
            Entry::new(name.into(), None, IconSource::default(), command.into())
        };
        let names = by_command(vec![
            entry("Calculator", "calc"),
            entry("Another", "calc"),
            entry("Files", "files"),
        ]);
        assert_eq!(names["calc"], "Calculator");
        assert_eq!(names["files"], "Files");
    }

    #[test]
    fn a_command_nothing_declares_has_a_name_of_ours_or_none() {
        set_names(&[("wmde-screenshot gui", "Screenshot")]);
        assert_eq!(name("wmde-screenshot gui").unwrap(), "Screenshot");
        let ours = ["window", "full", "screen"]
            .map(|what| name(&format!("wmde-screenshot {what}")).unwrap());
        assert!(ours.iter().all(|name| !name.starts_with("wmde-")));
        assert_eq!(name("something"), None);
    }

    #[test]
    fn a_search_matches_on_both_the_action_and_its_application() {
        let entry = Entry::new(
            "Нове вікно".to_string(),
            Some("WMDE Files".to_string()),
            IconSource::default(),
            "wmde-files".to_string(),
        );

        assert!(entry.matches("вікно"));
        assert!(entry.matches("files"));
        assert!(entry.matches("files вікно"));
        assert!(!entry.matches("термінал"));
    }
}
