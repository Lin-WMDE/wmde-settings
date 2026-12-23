//! What another machine does not have.
//!
//! Applied to the settings of a file from elsewhere, and not to a snapshot: that one goes back
//! exactly to what was here.

use std::collections::BTreeSet;
use std::fs;

use cosmic_theme::FontConfig;
use serde::{Deserialize, Serialize};

use crate::keys::Entry;
use crate::{Dirs, Note, pictures, rules};

const PANEL: &str = "fun.wmde.Panel.";

/// Families a font system stands in for by itself.
const GENERIC_FAMILIES: [&str; 7] = [
    "sans",
    "sans-serif",
    "serif",
    "mono",
    "monospace",
    "system-ui",
    "cursive",
];

/// What of this machine the settings refer to and only the session knows.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    /// The names of the connected monitors, such as `HDMI-A-1`.
    pub monitors: Vec<String>,
    /// The font families, in lower case.
    pub fonts: BTreeSet<String>,
}

impl Machine {
    /// Looks at the fonts, which takes a while.
    #[must_use]
    pub fn new(monitors: Vec<String>) -> Self {
        let mut fonts = fontdb::Database::new();
        fonts.load_system_fonts();
        Self {
            monitors,
            fonts: fonts
                .faces()
                .flat_map(|face| face.families.iter())
                .map(|(family, _)| family.to_lowercase())
                .collect(),
        }
    }

    fn has_font(&self, family: &str) -> bool {
        let family = family.to_lowercase();
        GENERIC_FAMILIES.contains(&family.as_str()) || self.fonts.contains(&family)
    }
}

/// `CosmicPanelOuput` of the panel.
#[derive(Debug, Deserialize, Serialize)]
enum Output {
    All,
    Active,
    Name(String),
}

/// Fits the settings to this machine and tells what did not fit.
pub fn adapt(entries: &mut Vec<Entry>, dirs: &Dirs, machine: &Machine) -> Vec<Note> {
    let mut notes = Vec::new();
    let installed = applets(dirs);
    for entry in entries.iter_mut() {
        if !entry.key.id.starts_with(PANEL) {
            continue;
        }
        let text = match entry.key.key.as_str() {
            "output" => on_a_monitor(entry, machine, &mut notes),
            "plugins_center" => entry.value::<Option<Vec<String>>>().map(|mut applets| {
                keep_installed(applets.as_mut(), &installed, &mut notes);
                ron::ser::to_string(&applets)
            }),
            "plugins_wings" => {
                entry
                    .value::<Option<(Vec<String>, Vec<String>)>>()
                    .map(|mut wings| {
                        if let Some((left, right)) = &mut wings {
                            keep_installed(Some(left), &installed, &mut notes);
                            keep_installed(Some(right), &installed, &mut notes);
                        }
                        ron::ser::to_string(&wings)
                    })
            }
            _ => None,
        };
        if let Some(Ok(text)) = text {
            entry.text = text;
        }
    }
    entries.retain(|entry| match missing(entry, dirs, machine) {
        Some(note) => {
            notes.push(note);
            false
        }
        None => true,
    });
    notes.sort();
    notes.dedup();
    notes
}

/// A panel bound to a monitor that is not here would be nowhere.
fn on_a_monitor(
    entry: &Entry,
    machine: &Machine,
    notes: &mut Vec<Note>,
) -> Option<ron::Result<String>> {
    let Output::Name(monitor) = entry.value()? else {
        return None;
    };
    if machine.monitors.contains(&monitor) {
        return None;
    }
    notes.push(Note::MissingMonitor(monitor));
    Some(ron::ser::to_string(&Output::All))
}

fn keep_installed(
    applets: Option<&mut Vec<String>>,
    installed: &BTreeSet<String>,
    notes: &mut Vec<Note>,
) {
    if let Some(applets) = applets {
        applets.retain(|applet| {
            let is_here = installed.contains(applet);
            if !is_here {
                notes.push(Note::MissingApplet(applet.clone()));
            }
            is_here
        });
    }
}

/// The names of the desktop entries of applets, which is what a panel knows them by. A panel runs
/// whatever entry it is told to, so other programs do not count.
fn applets(dirs: &Dirs) -> BTreeSet<String> {
    dirs.all_data()
        .flat_map(|data| walkdir::WalkDir::new(data.join("applications")).follow_links(true))
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "desktop")
                && fs::read_to_string(entry.path()).is_ok_and(|text| is_applet(&text))
        })
        .filter_map(|entry| Some(entry.path().file_stem()?.to_str()?.to_owned()))
        .collect()
}

fn is_applet(desktop_entry: &str) -> bool {
    desktop_entry
        .lines()
        .filter_map(|line| line.split_once('='))
        .any(|(key, _)| key.trim() == "X-CosmicApplet")
}

/// What a setting names and is not here. Without the setting its component has its default.
fn missing(entry: &Entry, dirs: &Dirs, machine: &Machine) -> Option<Note> {
    if let Some(path) = pictures::wallpaper(entry) {
        return (!path.exists()).then_some(Note::MissingWallpaper(path));
    }
    let id = entry.key.id.as_str();
    let is_theme = matches!(
        id,
        "fun.wmde.Theme.Dark"
            | "fun.wmde.Theme.Light"
            | "fun.wmde.Theme.Dark.Builder"
            | "fun.wmde.Theme.Light.Builder"
    ) || (id.starts_with(cosmic_theme_bundle_config::NAME)
        && (id.ends_with(".Theme") || id.ends_with(".Builder")));
    match entry.key.key.as_str() {
        "icon_theme" if is_theme => {
            let name: String = entry.value()?;
            (!has_icons(dirs, &name, "index.theme")).then_some(Note::MissingIconTheme(name))
        }
        "cursor_theme" if is_theme || id == rules::COMPOSITOR => {
            let name = entry.value::<Option<String>>()??;
            (!has_icons(dirs, &name, "cursors")).then_some(Note::MissingCursorTheme(name))
        }
        "font" | "mono_font" if is_theme => {
            let font: FontConfig = entry.value()?;
            (!machine.has_font(&font.family)).then_some(Note::MissingFont(font.family))
        }
        _ => None,
    }
}

/// Whether a theme of this name is where themes of icons and cursors are, with this in it.
fn has_icons(dirs: &Dirs, name: &str, part: &str) -> bool {
    // The name comes from a file of someone else, and is looked for by it.
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return false;
    }
    dirs.all_data()
        .map(|data| data.join("icons"))
        .chain([dirs.home.join(".icons")])
        .any(|icons| icons.join(name).join(part).exists())
}
