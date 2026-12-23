//! The settings of WMDE in one file.
//!
//! [`export`] writes them to a zip that can be carried to another machine, [`open`] reads one
//! back and checks all of it, and [`import`] puts it in place of the current settings.
//! [`snapshots`] keeps the same archives on this machine, one of them made before every import,
//! which is also what a failed import goes back to.

mod adapt;
mod apply;
mod archive;
mod collect;
mod commands;
mod keys;
mod manifest;
mod migrations;
mod pictures;
mod rules;
pub mod snapshots;
mod text;
mod version;

#[cfg(test)]
mod tests;

use std::fmt;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub use adapt::Machine;
pub use apply::{Report, import, news, recover, told};
pub use archive::{Archive, open};
pub use collect::{Exported, export};
pub use commands::{Command, Trigger, shown};
pub use manifest::Kind;
pub use version::Version;

/// How much an archive may hold. Counted while unpacking, not as the archive declares it.
pub(crate) mod limits {
    pub const ENTRIES: usize = 20_000;
    pub const MANIFEST: u64 = 8 * 1024 * 1024;
    pub const KEY: u64 = 1024 * 1024;
    pub const KEYS: u64 = 32 * 1024 * 1024;
    pub const PICTURES: u64 = 512 * 1024 * 1024;
    /// Pictures of one folder shown as a slideshow.
    pub const FOLDER: usize = 2_000;
    /// All commands are listed on the screen for the user to read.
    pub const COMMANDS: usize = 1_000;
    pub const COMMANDS_TEXT: usize = 256 * 1024;
}

/// The directories the settings of one user live in.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub home: PathBuf,
    /// `~/.config`
    pub config: PathBuf,
    /// `~/.local/share`
    pub data: PathBuf,
    /// `~/.local/state`
    pub state: PathBuf,
    /// `/run/user/<uid>`
    pub runtime: PathBuf,
    /// Where packages keep what is shared, `/usr/share` among them.
    pub system_data: Vec<PathBuf>,
}

impl Dirs {
    /// The directories of the user this process runs as.
    #[must_use]
    pub fn current() -> Option<Self> {
        let base = xdg::BaseDirectories::new();
        let config = base.get_config_home()?;
        let data = base.get_data_home()?;
        let state = base.get_state_home()?;
        let home = PathBuf::from(std::env::var_os("HOME").filter(|home| !home.is_empty())?);
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let uid = home.metadata().ok()?.uid();
                Some(PathBuf::from(format!("/run/user/{uid}")))
            })?;
        Some(Self {
            home,
            config,
            data,
            state,
            runtime,
            system_data: base.get_data_dirs(),
        })
    }

    /// `~/.config/wmde`
    pub(crate) fn keys(&self) -> PathBuf {
        self.config.join("wmde")
    }

    /// `~/.local/share/wmde`
    pub(crate) fn own_data(&self) -> PathBuf {
        self.data.join("wmde")
    }

    /// Everywhere data files are looked for, the user's own first.
    pub(crate) fn all_data(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.data.as_path()).chain(self.system_data.iter().map(PathBuf::as_path))
    }
}

/// What was left out or changed, for the user to know.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Note {
    /// The key could not be read, so it is as good as not set.
    UnreadableKey {
        id: String,
        key: String,
    },
    /// The key could not go into the snapshot, so it was not replaced either.
    UntouchedKey {
        id: String,
        key: String,
    },
    /// The archive holds a key that is not taken from archives.
    ExcludedKey {
        id: String,
        key: String,
    },
    /// The picture stays behind and its path goes in.
    PictureNotCarried(PathBuf),
    /// Passwords were cut out of this many addresses.
    PasswordsRemoved(usize),
    MissingApplet(String),
    MissingIconTheme(String),
    MissingCursorTheme(String),
    MissingFont(String),
    /// A panel was on a monitor that is not here, and is shown on all of them.
    MissingMonitor(String),
    MissingWallpaper(PathBuf),
}

#[derive(Debug)]
pub enum Error {
    /// The archive comes from a newer WMDE, which this one may not understand.
    Newer(String),
    /// Not an archive of settings at all.
    NotSettings,
    /// An archive of settings that does not hold together. The reason is for the log.
    Damaged(String),
    /// There is more of this than an archive may hold.
    TooMuch(&'static str),
    Io(PathBuf, io::Error),
    Config(cosmic_config::Error),
    /// Another import is running.
    Busy,
    /// The import failed and the settings are what they were before it.
    Undone(Box<Error>),
    /// The import failed, and so did going back. The snapshot is still there.
    NotUndone {
        import: Box<Error>,
        undo: Box<Error>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Newer(version) => write!(f, "the archive was made by WMDE {version:.32}"),
            Self::NotSettings => f.write_str("the file is not an archive of WMDE settings"),
            Self::Damaged(reason) => write!(f, "the archive is damaged: {reason}"),
            Self::TooMuch(what) => write!(f, "too many {what} for one archive"),
            Self::Io(path, why) => write!(f, "{}: {why}", path.display()),
            Self::Config(why) => why.fmt(f),
            Self::Busy => f.write_str("another import is running"),
            Self::Undone(why) => write!(f, "the import failed and was undone: {why}"),
            Self::NotUndone { import, undo } => {
                write!(f, "the import failed: {import}; undoing it failed: {undo}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<cosmic_config::Error> for Error {
    fn from(why: cosmic_config::Error) -> Self {
        Self::Config(why)
    }
}

/// Puts a path to an I/O error.
pub(crate) fn at(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Error {
    let path = path.into();
    move |why| Error::Io(path, why)
}
