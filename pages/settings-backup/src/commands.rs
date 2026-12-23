//! Commands among the settings.
//!
//! Some keys hold commands the desktop runs, on a key press or with none at all. An archive from
//! someone else brings theirs, so they are listed for the user before an import and can be left
//! out. Whoever adds a key that holds a command adds it here.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use cosmic_comp_config::{EavesdroppingKeyboardMode, XwaylandEavesdropping};
use cosmic_settings_config::shortcuts::action::System;
use cosmic_settings_config::shortcuts::{self, Action, Binding, Shortcuts};
use ron::value::RawValue;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::keys::{self, Entry};
use crate::{Dirs, Error, limits, rules};

/// Something an archive would have this machine do.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub trigger: Trigger,
    /// What is run. For [`Trigger::KeyCapture`], what programs get to see.
    pub text: String,
}

/// What a command runs on.
#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    Shortcut(Binding),
    /// A system action. Some of them run by themselves: the screen lock and suspend, on idle.
    System(System),
    /// A menu item of Files, by its name.
    FileAction(Arc<str>),
    /// Opening a terminal with a profile, by its name.
    Terminal(String),
    /// Not a command: X11 programs may watch the keyboard or the pointer.
    KeyCapture,
}

impl Command {
    /// How much there is to show of it.
    fn len(&self) -> usize {
        let name = match &self.trigger {
            Trigger::FileAction(name) => name.len(),
            Trigger::Terminal(name) => name.len(),
            Trigger::Shortcut(_) | Trigger::System(_) | Trigger::KeyCapture => 0,
        };
        self.text.len() + name
    }
}

/// How many spaces in a row are shown as they are. More could push the rest out of sight.
const SPACES: usize = 4;

/// A text from a file of someone else, with nothing in it that hides or reorders the rest of it.
#[must_use]
pub fn shown(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        let spaces = rest.len() - rest.trim_start_matches(' ').len();
        if spaces > SPACES {
            shown.push_str(&format!("\\u{{20}}{{{spaces}}}"));
            rest = &rest[spaces..];
            continue;
        }
        if hides(ch) {
            shown.extend(ch.escape_unicode());
        } else {
            shown.push(ch);
        }
        rest = &rest[ch.len_utf8()..];
    }
    shown
}

/// Whether a character shows nothing of itself: blanks other than the space, the marks and
/// overrides of the text direction, and what Unicode calls default ignorable.
fn hides(ch: char) -> bool {
    ch.is_control()
        || (ch.is_whitespace() && ch != ' ')
        || matches!(ch,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// The keys that hold commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Holder {
    Shortcuts,
    SystemActions,
    FileActions,
    Profiles,
    KeyCapture,
}

fn holder(entry: &Entry) -> Option<Holder> {
    match (entry.key.id.as_str(), entry.key.key.as_str()) {
        (shortcuts::ID, "custom" | "defaults") => Some(Holder::Shortcuts),
        (shortcuts::ID, "system_actions") => Some(Holder::SystemActions),
        ("fun.wmde.files", "context_actions") => Some(Holder::FileActions),
        ("fun.wmde.term", "profiles") => Some(Holder::Profiles),
        (rules::COMPOSITOR, "xwayland_eavesdropping") => Some(Holder::KeyCapture),
        _ => None,
    }
}

/// A menu item of Files, as far as it matters here.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FileAction {
    name: String,
    steps: Vec<String>,
}

/// A profile of the terminal, as far as it matters here.
#[derive(Debug, Deserialize)]
struct Profile {
    name: String,
    #[serde(default)]
    command: String,
}

/// The profiles of the terminal. By what it numbers them is its own business.
type Profiles = Pairs<Box<RawValue>, Box<RawValue>>;

/// A map in the order it is written, with the parts nobody here looks into kept as they are.
struct Pairs<K, V>(Vec<(K, V)>);

impl<'de, K: Deserialize<'de>, V: Deserialize<'de>> Deserialize<'de> for Pairs<K, V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PairsVisitor<K, V>(PhantomData<(K, V)>);

        impl<'de, K: Deserialize<'de>, V: Deserialize<'de>> Visitor<'de> for PairsVisitor<K, V> {
            type Value = Pairs<K, V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    pairs.push(pair);
                }
                Ok(Pairs(pairs))
            }
        }

        deserializer.deserialize_map(PairsVisitor(PhantomData))
    }
}

impl<K: Serialize, V: Serialize> Serialize for Pairs<K, V> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(key, value)| (key, value)))
    }
}

/// Whether the commands of a key can be told. True for a key that holds none.
pub fn is_readable(entry: &Entry) -> bool {
    read(entry).is_some()
}

/// The commands of a key.
fn of(entry: &Entry) -> Vec<Command> {
    read(entry).unwrap_or_default()
}

/// The commands of settings that go from one machine to another. One that cannot be shown must
/// not get through, and neither must more of them than anybody would read.
pub fn all(entries: &[Entry]) -> Result<Vec<Command>, Error> {
    let mut commands = Vec::new();
    let mut size = 0;
    for entry in entries {
        let own = read(entry)
            .ok_or_else(|| Error::Damaged(format!("{}: not readable", entry.key.path())))?;
        size += own.iter().map(Command::len).sum::<usize>();
        commands.extend(own);
        if commands.len() > limits::COMMANDS || size > limits::COMMANDS_TEXT {
            return Err(Error::TooMuch("commands"));
        }
    }
    Ok(commands)
}

fn read(entry: &Entry) -> Option<Vec<Command>> {
    let Some(holder) = holder(entry) else {
        return Some(Vec::new());
    };
    let text = entry.text.as_str();
    Some(match holder {
        Holder::Shortcuts => of_shortcuts(&ron::from_str(text).ok()?),
        Holder::SystemActions => {
            let Pairs(actions) = ron::from_str::<Pairs<Box<RawValue>, String>>(text).ok()?;
            actions
                .iter()
                .filter_map(|(action, command)| of_system_action(action, command))
                .collect()
        }
        Holder::FileActions => ron::from_str::<Vec<Box<RawValue>>>(text)
            .ok()?
            .iter()
            .map(|action| of_file_action(action))
            .collect::<Option<Vec<_>>>()?
            .concat(),
        Holder::Profiles => ron::from_str::<Profiles>(text)
            .ok()?
            .0
            .iter()
            .map(|(_, profile)| of_profile(profile))
            .collect::<Option<Vec<_>>>()?
            .concat(),
        Holder::KeyCapture => of_key_capture(ron::from_str(text).ok()?),
    })
}

fn of_shortcuts(shortcuts: &Shortcuts) -> Vec<Command> {
    let mut commands: Vec<Command> = shortcuts
        .0
        .iter()
        .filter_map(|(binding, action)| match action {
            Action::Spawn(command) => Some(Command {
                trigger: Trigger::Shortcut(binding.clone()),
                text: command.clone(),
            }),
            _ => None,
        })
        .collect();
    // A map has no order of its own, and a list on the screen needs one.
    commands.sort_by(|a, b| a.text.cmp(&b.text));
    commands
}

/// An action this stack does not know is one it does not run.
fn of_system_action(action: &RawValue, command: &str) -> Option<Command> {
    Some(Command {
        trigger: Trigger::System(action.into_rust().ok()?),
        text: command.to_owned(),
    })
}

fn of_file_action(action: &RawValue) -> Option<Vec<Command>> {
    let FileAction { name, steps } = action.into_rust().ok()?;
    let name = Arc::<str>::from(name);
    Some(
        steps
            .into_iter()
            .map(|text| Command {
                trigger: Trigger::FileAction(Arc::clone(&name)),
                text,
            })
            .collect(),
    )
}

/// A profile without a command opens the shell of the user.
fn of_profile(profile: &RawValue) -> Option<Vec<Command>> {
    let Profile { name, command } = profile.into_rust().ok()?;
    if command.trim().is_empty() {
        return Some(Vec::new());
    }
    Some(vec![Command {
        trigger: Trigger::Terminal(name),
        text: command,
    }])
}

fn of_key_capture(access: XwaylandEavesdropping) -> Vec<Command> {
    let mut seen = Vec::new();
    if access.keyboard != EavesdroppingKeyboardMode::None {
        seen.push(format!("keyboard: {:?}", access.keyboard));
    }
    if access.pointer {
        seen.push("pointer".to_owned());
    }
    if seen.is_empty() {
        return Vec::new();
    }
    vec![Command {
        trigger: Trigger::KeyCapture,
        text: seen.join(", "),
    }]
}

/// The commands that neither the settings of the user nor those of the packages have.
pub fn new_ones(dirs: &Dirs, commands: &[Command]) -> Result<Vec<Command>, Error> {
    let mut known = Vec::new();
    for root in dirs
        .system_data
        .iter()
        .map(|data| data.join("wmde"))
        .chain([dirs.keys()])
    {
        for entry in keys::read_from(&root)?.0 {
            known.extend(of(&entry));
        }
    }
    Ok(commands
        .iter()
        .filter(|command| !known.contains(command))
        .cloned()
        .collect())
}

/// Leaves out the commands the user refused, each with what it was part of: the shortcut, the
/// menu item, the profile.
pub fn refuse(entries: &mut Vec<Entry>, refused: &[Command]) -> Result<(), Error> {
    if refused.is_empty() {
        return Ok(());
    }
    let is_refused = |command: &Command| refused.contains(command);
    entries.retain(|entry| {
        holder(entry) != Some(Holder::KeyCapture) || !of(entry).iter().any(is_refused)
    });
    for entry in entries {
        if !of(entry).iter().any(is_refused) {
            continue;
        }
        let unreadable =
            |why: &dyn fmt::Display| Error::Damaged(format!("{}: {why}", entry.key.path()));
        let text = entry.text.as_str();
        let left = match holder(entry) {
            Some(Holder::Shortcuts) => {
                let mut map: Shortcuts = ron::from_str(text).map_err(|why| unreadable(&why))?;
                map.0.retain(|binding, action| {
                    let one = Shortcuts([(binding.clone(), action.clone())].into());
                    !of_shortcuts(&one).iter().any(is_refused)
                });
                pretty(&map)
            }
            Some(Holder::SystemActions) => {
                let mut map: Pairs<Box<RawValue>, String> =
                    ron::from_str(text).map_err(|why| unreadable(&why))?;
                map.0.retain(|(action, command)| {
                    !of_system_action(action, command).iter().any(is_refused)
                });
                pretty(&map)
            }
            Some(Holder::FileActions) => {
                let mut list: Vec<Box<RawValue>> =
                    ron::from_str(text).map_err(|why| unreadable(&why))?;
                list.retain(|action| !of_file_action(action).iter().flatten().any(is_refused));
                pretty(&list)
            }
            Some(Holder::Profiles) => {
                let mut map: Profiles = ron::from_str(text).map_err(|why| unreadable(&why))?;
                map.0
                    .retain(|(_, profile)| !of_profile(profile).iter().flatten().any(is_refused));
                pretty(&map)
            }
            Some(Holder::KeyCapture) | None => continue,
        };
        entry.text = left.map_err(|why| unreadable(&why))?;
    }
    Ok(())
}

fn pretty(value: &impl Serialize) -> Result<String, ron::Error> {
    ron::ser::to_string_pretty(value, ron::ser::PrettyConfig::new())
}

#[cfg(test)]
mod tests {
    use super::shown;

    #[test]
    fn nothing_of_a_command_hides() {
        assert_eq!(shown("echo 'привіт' | tee ~/a"), "echo 'привіт' | tee ~/a");
        assert_eq!(shown("ls\n\trm"), "ls\\u{a}\\u{9}rm");
        assert_eq!(shown("a\u{202e}b\u{200b}c"), "a\\u{202e}b\\u{200b}c");
        assert_eq!(shown("a    b     c"), "a    b\\u{20}{5}c");
        for blank in ['\u{a0}', '\u{3000}', '\u{3164}', '\u{115f}', '\u{2800}'] {
            assert!(!shown(&format!("a{blank}b")).contains(blank));
        }
    }
}
