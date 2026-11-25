// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: optional components - the "Додаткові компоненти" page and its root helper.
//!
//! A component is a pacman meta-package `wmde-component-<id>` plus a description file
//! `<id>.ron` shipped by the `wmde-components` package. The meta-package's `depends` is the
//! only record of what a component installs. The description carries what pacman cannot:
//! names and text in both languages, the icon, the category, and the extras the helper adds
//! by hand (language packs, the 32-bit NVIDIA driver, groups).
//!
//! Settings and `wmde-pkg-helper` share this crate. The helper runs as root, so nothing here
//! goes beyond serde, ron and libc.

use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

/// A label in several languages: `""` is English and must be present, `"uk"` and the rest
/// are optional. The same shape as the applet settings schemas.
pub type L10n = HashMap<String, String>;

/// The descriptions. The page and the root helper both read this directory and nothing
/// else on the XDG path: a user-writable copy must never decide what root installs, and a
/// box the helper would refuse must not be shown.
pub const SYSTEM_DIR: &str = "/usr/share/wmde/optional-components";

/// Meta-package name prefix: the component `gimp` is the package `wmde-component-gimp`.
pub const META_PREFIX: &str = "wmde-component-";

/// Where the package installs the helper; the polkit action names this path.
pub const HELPER_PATH: &str = "/usr/lib/wmde/wmde-pkg-helper";

/// pacman's local database: one directory per installed package, `<name>-<ver>-<rel>`.
pub const LOCAL_DB: &str = "/var/lib/pacman/local";

/// pacman's lock file: present while any pacman, yay or the helper itself runs.
pub const DB_LOCK: &str = "/var/lib/pacman/db.lck";

/// Transient units are `wmde-pkg-<verb>`: the transaction runs in one, so closing Settings
/// cannot kill pacman in the middle of a commit. Every verb shares the prefix, so one glob
/// tells whether any of them (this page's or the system update's) is running.
pub const UNIT_PREFIX: &str = "wmde-pkg-";

/// Runtime directory for `<verb>.log` (the transaction's output, 0644) and `<verb>.result`
/// (how it ended). Shared with the system update, which uses the same layout.
pub const RUN_DIR: &str = "/run/wmde";

/// The verb of this page.
pub const APPLY: &str = "apply";

/// The unit of a verb: `wmde-pkg-apply.service`.
#[must_use]
pub fn unit(verb: &str) -> String {
    format!("{UNIT_PREFIX}{verb}.service")
}

/// `/run/wmde/<verb>.log`.
#[must_use]
pub fn log_path(verb: &str) -> PathBuf {
    Path::new(RUN_DIR).join(format!("{verb}.log"))
}

/// `/run/wmde/<verb>.result`.
#[must_use]
pub fn result_path(verb: &str) -> PathBuf {
    Path::new(RUN_DIR).join(format!("{verb}.result"))
}

/// `/run/wmde/pkg.lock`: every verb holds it exclusively from its checks until its unit
/// ends, so two requests cannot both pass the checks and then clobber each other's log.
#[must_use]
pub fn lock_path() -> PathBuf {
    Path::new(RUN_DIR).join("pkg.lock")
}

/// Description format version this build understands.
pub const SUPPORTED: u32 = 1;

/// Exit codes of `wmde-pkg-helper`. pkexec itself uses 126 (dialog dismissed) and 127
/// (not authorised).
pub mod exit {
    pub const OK: u8 = 0;
    /// Another pacman holds the database, or a transaction is already running.
    pub const BUSY: u8 = 10;
    /// Bad arguments, unknown component, or not started the way it has to be.
    pub const USAGE: u8 = 11;
    /// pacman (or a step after it) failed.
    pub const FAILED: u8 = 12;
}

/// What the user has to do after the change takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum After {
    /// Log out and back in: a new group only reaches a new session.
    Relogin,
    /// Reboot: a kernel module may not load into the running kernel.
    Reboot,
}

/// The strongest "after" of several: a reboot covers a relogin.
#[must_use]
pub fn after_of(afters: impl IntoIterator<Item = After>) -> Option<After> {
    afters
        .into_iter()
        .fold(None, |found, after| match (found, after) {
            (Some(After::Reboot), _) | (_, After::Reboot) => Some(After::Reboot),
            _ => Some(After::Relogin),
        })
}

/// What `<verb>.result` records: `exit=N` and `after=none|relogin|reboot`, one per line.
/// Written last and atomically, so a log without a result means the transaction died.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished {
    pub exit: u8,
    pub after: Option<After>,
}

impl Finished {
    #[must_use]
    pub fn to_text(&self) -> String {
        let after = match self.after {
            None => "none",
            Some(After::Relogin) => "relogin",
            Some(After::Reboot) => "reboot",
        };
        format!("exit={}\nafter={after}\n", self.exit)
    }

    /// Unknown keys are ignored (the system update adds `snapshot=`); `exit` is required.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut exit = None;
        let mut after = None;
        for line in text.lines() {
            match line.trim().split_once('=') {
                Some(("exit", value)) => exit = value.parse().ok(),
                Some(("after", "relogin")) => after = Some(After::Relogin),
                Some(("after", "reboot")) => after = Some(After::Reboot),
                _ => {}
            }
        }
        Some(Self { exit: exit?, after })
    }
}

/// One description file, checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    pub id: String,
    pub category: String,
    pub icon: String,
    pub name: L10n,
    pub description: L10n,
    /// Prefix of the language packs that belong to the program, e.g. `firefox-i18n`.
    pub langpacks: Option<String>,
    /// Also install the 32-bit part of the NVIDIA driver in use (Steam).
    pub gpu_lib32: bool,
    /// Groups the invoking user is added to.
    pub groups: Vec<String>,
    pub after: Option<After>,
}

impl Component {
    /// The meta-package that is this component.
    #[must_use]
    pub fn package(&self) -> String {
        format!("{META_PREFIX}{}", self.id)
    }
}

#[derive(Debug, Deserialize)]
struct Raw {
    schema: u32,
    category: String,
    #[serde(default)]
    icon: String,
    name: L10n,
    #[serde(default)]
    description: L10n,
    #[serde(default)]
    langpacks: Option<String>,
    #[serde(default)]
    gpu_lib32: bool,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    after: Option<After>,
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Parse(ron::error::SpannedError),
    Schema(u32),
    Invalid(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::Parse(err) => write!(f, "{err}"),
            Self::Schema(found) => write!(f, "schema {found}, this build reads {SUPPORTED}"),
            Self::Invalid(what) => write!(f, "invalid {what}"),
        }
    }
}

impl std::error::Error for Error {}

/// Pick one language out of a label: the environment's languages most specific first
/// (`uk_UA` before `uk`, as `freedesktop_desktop_entry::get_languages_from_env` lists them),
/// then English under `""`. The same rule as the applet settings schemas
/// (`pages/applets/schema/l10n.rs`), repeated here because that module only exists in
/// Wayland builds and this page does not.
#[must_use]
pub fn resolve(label: &L10n, languages: &[String]) -> String {
    for language in languages {
        if let Some(text) = label.get(language.as_str()) {
            return text.clone();
        }
        if let Some((base, _)) = language.split_once(['_', '.', '@'])
            && let Some(text) = label.get(base)
        {
            return text.clone();
        }
    }

    label.get("").cloned().unwrap_or_default()
}

/// Description files are written by hand: `langpacks: "firefox-i18n"` without `Some(..)`.
fn options() -> ron::Options {
    ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
}

/// A component id: what follows `wmde-component-` in the package name and names the file.
///
/// Ids reach pacman as arguments, so the alphabet is narrow and a leading `-` (an option)
/// is impossible.
#[must_use]
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A package or group name taken from a description file. Narrower than pacman allows,
/// wide enough for every name in use; never starts with `-` or `.`.
fn valid_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'+' | b'.')
        })
}

/// Parse one description. Kept apart from the disk so it can be tested.
///
/// # Errors
///
/// A bad id, RON that does not parse, an unknown schema version, or a field that fails
/// its check.
pub fn parse(id: &str, text: &str) -> Result<Component, Error> {
    if !valid_id(id) {
        return Err(Error::Invalid("id"));
    }

    let raw: Raw = options().from_str(text).map_err(Error::Parse)?;

    if raw.schema != SUPPORTED {
        return Err(Error::Schema(raw.schema));
    }
    if raw.name.get("").is_none_or(String::is_empty) {
        return Err(Error::Invalid("name: the \"\" (English) key is required"));
    }
    if raw.langpacks.as_deref().is_some_and(|p| !valid_name(p)) {
        return Err(Error::Invalid("langpacks"));
    }
    if raw.groups.iter().any(|g| !valid_name(g)) {
        return Err(Error::Invalid("groups"));
    }

    Ok(Component {
        id: id.to_owned(),
        category: raw.category,
        icon: raw.icon,
        name: raw.name,
        description: raw.description,
        langpacks: raw.langpacks,
        gpu_lib32: raw.gpu_lib32,
        groups: raw.groups,
        after: raw.after,
    })
}

/// Read and parse `<dir>/<id>.ron`.
///
/// # Errors
///
/// The file cannot be read, or [`parse`] fails.
pub fn load(dir: &Path, id: &str) -> Result<Component, Error> {
    if !valid_id(id) {
        return Err(Error::Invalid("id"));
    }
    let text = std::fs::read_to_string(dir.join(format!("{id}.ron"))).map_err(Error::Io)?;
    parse(id, &text)
}

/// Every description in `dir`, sorted by id. A file that fails is returned as an error
/// next to the good ones instead of hiding the whole list.
pub fn load_dir(dir: &Path) -> Vec<Result<Component, (PathBuf, Error)>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "ron"))
        .collect();
    paths.sort();

    paths
        .into_iter()
        .filter_map(|path| {
            let id = path.file_stem()?.to_str()?.to_owned();
            Some(
                std::fs::read_to_string(&path)
                    .map_err(Error::Io)
                    .and_then(|text| parse(&id, &text))
                    .map_err(|err| (path, err)),
            )
        })
        .collect()
}

/// The package name out of a local database directory name: `gimp-3.0.4-1` -> `gimp`,
/// `wmde-component-gimp-1-1` -> `wmde-component-gimp`. Version and release never contain
/// `-`, so the last two dashes are the separators.
#[must_use]
pub fn package_name(dir_name: &str) -> Option<&str> {
    let mut parts = dir_name.rsplitn(3, '-');
    let _release = parts.next()?;
    let _version = parts.next()?;
    parts.next().filter(|name| !name.is_empty())
}

/// Names of all installed packages, read from pacman's local database without running
/// pacman (and without root).
///
/// # Errors
///
/// The database directory cannot be read.
pub fn installed_names(local_db: &Path) -> std::io::Result<BTreeSet<String>> {
    Ok(std::fs::read_dir(local_db)?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name();
            package_name(name.to_str()?).map(str::to_owned)
        })
        .collect())
}

/// Ids of the installed components.
#[must_use]
pub fn installed_components(names: &BTreeSet<String>) -> BTreeSet<String> {
    names
        .iter()
        .filter_map(|name| name.strip_prefix(META_PREFIX))
        .map(str::to_owned)
        .collect()
}

/// The system's languages as language-pack suffixes, from `/etc/locale.conf`: `LANG` and
/// every `LC_*`, `uk_UA.UTF-8` -> `uk-ua`, deduplicated. Everything the installer's
/// `langpacks` script (sed) accepts gives the same result here; this also takes quoted
/// values and surrounding blanks, which the script skips.
#[must_use]
pub fn languages(locale_conf: &str) -> Vec<String> {
    let mut found = BTreeSet::new();

    for line in locale_conf.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        if key != "LANG"
            && !key.strip_prefix("LC_").is_some_and(|rest| {
                !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_uppercase())
            })
        {
            continue;
        }

        let value = value.trim_matches('"');
        let language: String = value.chars().take_while(char::is_ascii_lowercase).collect();
        let Some(rest) = value[language.len()..]
            .strip_prefix('_')
            .filter(|_| !language.is_empty())
        else {
            continue;
        };
        let region: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();

        found.insert(format!("{language}-{region}").to_ascii_lowercase());
    }

    found.into_iter().collect()
}

/// Language packs to try for one language, most specific first: `firefox-i18n-pt-br`, then
/// `firefox-i18n-pt`. English needs none: every program ships it.
#[must_use]
pub fn langpack_candidates(prefix: &str, language: &str) -> Vec<String> {
    let short = language.split('-').next().unwrap_or(language);
    if short.is_empty() || short == "en" {
        return Vec::new();
    }

    let mut candidates = vec![format!("{prefix}-{language}")];
    if short != language {
        candidates.push(format!("{prefix}-{short}"));
    }
    candidates
}

/// The NVIDIA packages to install with Steam, keyed off the driver the installer left
/// behind, exactly as its `drivers` script does: each 32-bit part goes in one transaction
/// with its 64-bit packages, because `lib32-nvidia-utils` requires the same version.
#[must_use]
pub fn nvidia_lib32(installed: &BTreeSet<String>) -> &'static [&'static str] {
    if installed.contains("nvidia-open") {
        &["linux", "nvidia-open", "nvidia-utils", "lib32-nvidia-utils"]
    } else if installed.contains("nvidia-580xx-utils") {
        &[
            "nvidia-580xx-dkms",
            "nvidia-580xx-utils",
            "lib32-nvidia-580xx-utils",
        ]
    } else {
        &[]
    }
}

/// What the helper was asked to do.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub remove: Vec<String>,
    pub install: Vec<String>,
    /// The user who asked, for groups. Only the internal `transact` verb takes it.
    pub uid: Option<u32>,
}

impl Plan {
    /// `[--remove ID...] [--install ID...]`, plus `--uid N` when `with_uid`. Nothing else
    /// is accepted: no option is ever passed through to pacman.
    ///
    /// # Errors
    ///
    /// A message for the caller: an unknown argument, a bad id or uid, an empty plan, or
    /// one id asked to be both removed and installed.
    pub fn parse(args: &[String], with_uid: bool) -> Result<Self, String> {
        enum Mode {
            None,
            Remove,
            Install,
        }

        let mut plan = Self::default();
        let mut mode = Mode::None;
        let mut args = args.iter();

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--remove" => mode = Mode::Remove,
                "--install" => mode = Mode::Install,
                "--uid" if with_uid => {
                    let value = args.next().ok_or("--uid needs a value")?;
                    plan.uid = Some(value.parse().map_err(|_| format!("bad uid: {value}"))?);
                }
                id if valid_id(id) => match mode {
                    Mode::Remove => push_unique(&mut plan.remove, id),
                    Mode::Install => push_unique(&mut plan.install, id),
                    Mode::None => return Err(format!("{id}: --install or --remove first")),
                },
                other => return Err(format!("unexpected argument: {other}")),
            }
        }

        if plan.remove.is_empty() && plan.install.is_empty() {
            return Err("nothing to do".into());
        }
        if let Some(id) = plan.remove.iter().find(|id| plan.install.contains(id)) {
            return Err(format!("{id}: both --remove and --install"));
        }
        if with_uid && plan.uid.is_none() {
            return Err("--uid is required".into());
        }

        Ok(plan)
    }

    /// The arguments that make [`Plan::parse`] return this plan again.
    #[must_use]
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(uid) = self.uid {
            args.extend(["--uid".to_owned(), uid.to_string()]);
        }
        if !self.remove.is_empty() {
            args.push("--remove".to_owned());
            args.extend(self.remove.iter().cloned());
        }
        if !self.install.is_empty() {
            args.push("--install".to_owned());
            args.extend(self.install.iter().cloned());
        }
        args
    }
}

fn push_unique(list: &mut Vec<String>, id: &str) {
    if !list.iter().any(|known| known == id) {
        list.push(id.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIMP: &str = r#"(
        schema: 1,
        category: "graphics",
        icon: "gimp",
        name: { "": "GIMP" },
        description: { "": "Raster image editor", "uk": "Растровий графічний редактор" },
        langpacks: None,
        gpu_lib32: false,
        groups: [],
        after: None,
    )"#;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_a_full_description() {
        let c = parse("gimp", GIMP).unwrap();
        assert_eq!(c.id, "gimp");
        assert_eq!(c.category, "graphics");
        assert_eq!(c.package(), "wmde-component-gimp");
        assert_eq!(c.description["uk"], "Растровий графічний редактор");
        assert_eq!(c.after, None);
    }

    #[test]
    fn optional_fields_take_plain_values_and_may_be_left_out() {
        let text = r#"(schema: 1, category: "system", name: { "": "Docker" },
            langpacks: "firefox-i18n", groups: ["docker"], after: Relogin)"#;
        let c = parse("docker", text).unwrap();
        assert_eq!(c.langpacks.as_deref(), Some("firefox-i18n"));
        assert_eq!(c.groups, ["docker"]);
        assert_eq!(c.after, Some(After::Relogin));
        assert!(!c.gpu_lib32);
        assert_eq!(c.icon, "");
    }

    #[test]
    fn rejects_bad_descriptions() {
        assert!(matches!(
            parse("x", r#"(schema: 2, category: "a", name: { "": "X" })"#),
            Err(Error::Schema(2))
        ));
        assert!(matches!(
            parse("x", r#"(schema: 1, category: "a", name: { "uk": "Х" })"#),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            parse(
                "x",
                r#"(schema: 1, category: "a", name: { "": "X" }, groups: ["-r"])"#
            ),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            parse(
                "x",
                r#"(schema: 1, category: "a", name: { "": "X" }, langpacks: "--x")"#
            ),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(parse("Bad", GIMP), Err(Error::Invalid(_))));
    }

    #[test]
    fn labels_fall_back_from_region_to_language_to_english() {
        let c = parse("gimp", GIMP).unwrap();
        let uk = ["uk_UA".to_owned()];
        assert_eq!(resolve(&c.description, &uk), "Растровий графічний редактор");
        assert_eq!(
            resolve(&c.description, &["de".to_owned()]),
            "Raster image editor"
        );
        assert_eq!(resolve(&c.name, &uk), "GIMP");
    }

    #[test]
    fn results_round_trip_and_tolerate_extra_keys() {
        let finished = Finished {
            exit: 12,
            after: Some(After::Reboot),
        };
        assert_eq!(Finished::parse(&finished.to_text()), Some(finished));
        assert_eq!(
            Finished::parse("exit=0\nsnapshot=42\n"),
            Some(Finished {
                exit: 0,
                after: None
            })
        );
        assert_eq!(Finished::parse("after=reboot\n"), None);
        assert_eq!(unit(APPLY), "wmde-pkg-apply.service");
        assert_eq!(result_path(APPLY), Path::new("/run/wmde/apply.result"));
    }

    #[test]
    fn a_reboot_covers_a_relogin() {
        assert_eq!(after_of([]), None);
        assert_eq!(after_of([After::Relogin]), Some(After::Relogin));
        assert_eq!(
            after_of([After::Relogin, After::Reboot, After::Relogin]),
            Some(After::Reboot)
        );
    }

    #[test]
    fn ids_cannot_become_options_or_paths() {
        assert!(valid_id("ssh-server"));
        assert!(valid_id("3d-printing"));
        assert!(!valid_id(""));
        assert!(!valid_id("-rf"));
        assert!(!valid_id("../etc"));
        assert!(!valid_id("Gimp"));
        assert!(!valid_id("a b"));
        assert!(!valid_id(&"a".repeat(65)));
    }

    #[test]
    fn package_names_come_out_of_database_directories() {
        assert_eq!(package_name("gimp-3.0.4-1"), Some("gimp"));
        assert_eq!(
            package_name("wmde-component-ssh-server-1-1"),
            Some("wmde-component-ssh-server")
        );
        assert_eq!(package_name("vivaldi-1:7.5.3735.62-1"), Some("vivaldi"));
        assert_eq!(package_name("ALPM_DB_VERSION"), None);
        assert_eq!(package_name("x-1"), None);
    }

    #[test]
    fn installed_components_are_the_meta_packages() {
        let names: BTreeSet<String> = [
            "gimp",
            "wmde-component-gimp",
            "wmde-components",
            "wmde-settings",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let ids: Vec<_> = installed_components(&names).into_iter().collect();
        assert_eq!(ids, ["gimp"]);
    }

    #[test]
    fn languages_follow_the_installer_script() {
        let conf = "LANG=uk_UA.UTF-8\nLC_TIME=\"pt_BR.UTF-8\"\nLC_MONETARY=uk_UA.UTF-8\n\
                    LC_ALL=C\n# LANG=fr_FR.UTF-8\nLANGUAGE=de_DE\nLC_PAPER=en_GB.UTF-8\n";
        assert_eq!(languages(conf), ["en-gb", "pt-br", "uk-ua"]);
        assert_eq!(languages("LANG=C.UTF-8\n"), Vec::<String>::new());
    }

    #[test]
    fn langpacks_try_the_region_first_and_skip_english() {
        assert_eq!(
            langpack_candidates("firefox-i18n", "pt-br"),
            ["firefox-i18n-pt-br", "firefox-i18n-pt"]
        );
        assert_eq!(
            langpack_candidates("thunderbird-i18n", "uk"),
            ["thunderbird-i18n-uk"]
        );
        assert_eq!(
            langpack_candidates("firefox-i18n", "en-us"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn nvidia_follows_the_installed_driver() {
        let with = |name: &str| -> BTreeSet<String> { [name.to_owned()].into_iter().collect() };
        assert!(nvidia_lib32(&with("nvidia-open")).contains(&"lib32-nvidia-utils"));
        assert!(nvidia_lib32(&with("nvidia-580xx-utils")).contains(&"lib32-nvidia-580xx-utils"));
        assert_eq!(nvidia_lib32(&with("mesa")), &[] as &[&str]);
    }

    #[test]
    fn plans_accept_only_ids() {
        let plan = Plan::parse(
            &strings(&["--remove", "gimp", "--install", "vlc", "codecs", "vlc"]),
            false,
        )
        .unwrap();
        assert_eq!(plan.remove, ["gimp"]);
        assert_eq!(plan.install, ["vlc", "codecs"]);
        assert_eq!(Plan::parse(&plan.to_args(), false).unwrap(), plan);

        assert!(Plan::parse(&strings(&["gimp"]), false).is_err());
        assert!(Plan::parse(&strings(&[]), false).is_err());
        assert!(Plan::parse(&strings(&["--install", "--overwrite"]), false).is_err());
        assert!(Plan::parse(&strings(&["--install", "gimp", "--remove", "gimp"]), false).is_err());
        assert!(Plan::parse(&strings(&["--uid", "1000", "--install", "gimp"]), false).is_err());
    }

    #[test]
    fn transact_plans_carry_the_user() {
        let plan = Plan::parse(&strings(&["--uid", "1000", "--install", "docker"]), true).unwrap();
        assert_eq!(plan.uid, Some(1000));
        assert_eq!(Plan::parse(&plan.to_args(), true).unwrap(), plan);
        assert!(Plan::parse(&strings(&["--install", "docker"]), true).is_err());
        assert!(Plan::parse(&strings(&["--uid", "x", "--install", "docker"]), true).is_err());
    }
}
