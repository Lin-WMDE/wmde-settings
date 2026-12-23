//! `manifest.ron`, the list of what an archive holds.

use serde::{Deserialize, Serialize};

/// Grows only when a field that exists changes its meaning. A new field needs no new format:
/// an older stack refuses an archive of a newer one by its version.
pub const FORMAT: u32 = 1;

pub const NAME: &str = "manifest.ron";
pub const CONFIG: &str = "config";
pub const DATA: &str = "data";
pub const WALLPAPERS: &str = "wallpapers";

/// What has to be read before it is known whether the rest can be.
#[derive(Debug, Deserialize)]
pub struct Head {
    pub format: u32,
    pub stack: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Manifest {
    pub format: u32,
    /// The version of WMDE that wrote the archive.
    pub stack: String,
    /// UTC, ISO 8601.
    pub created: String,
    pub kind: Kind,
    pub keys: Vec<Key>,
    /// Keys that were there and could not go in. Going back to a snapshot leaves them alone.
    #[serde(default)]
    pub left_out: Vec<Key>,
    pub files: Vec<Carried>,
}

/// Why an archive was made.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Kind {
    /// To be carried away.
    Export,
    /// Asked for by the user, stays on this machine.
    Snapshot,
    /// Made by itself before an import.
    BeforeImport,
}

/// A key, kept at `config/<id>/v<version>/<key>`.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Key {
    pub id: String,
    pub version: u64,
    pub key: String,
}

impl Key {
    #[must_use]
    pub fn path(&self) -> String {
        format!("{CONFIG}/{}/v{}/{}", self.id, self.version, self.key)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Carried {
    pub kind: FileKind,
    /// Where it is in the archive.
    pub path: String,
    /// Where it was, with tokens for the directories of the user.
    pub source: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum FileKind {
    Wallpaper,
}
