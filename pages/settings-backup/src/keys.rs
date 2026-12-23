//! The keys as they lie on disk.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cosmic_config::{Config, ConfigSet};
use ron::value::RawValue;

use crate::manifest::Key;
use crate::{Dirs, Error, Note, at, limits, rules};

/// A key and its RON text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub key: Key,
    pub text: String,
}

impl Entry {
    pub fn is(&self, id: &str, key: &str) -> bool {
        self.key.id == id && self.key.key == key
    }

    /// The value, if it is of this type.
    pub fn value<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        ron::from_str(&self.text).ok()
    }
}

/// Whether a text can be kept as a key: `ron` refuses it otherwise, also when it nests too deep.
pub fn is_ron(text: &str) -> bool {
    RawValue::from_ron(text).is_ok()
}

/// Every key of the user that belongs in an archive, in a fixed order.
pub fn read(dirs: &Dirs) -> Result<(Vec<Entry>, Vec<Note>), Error> {
    read_from(&dirs.keys())
}

pub fn read_from(root: &Path) -> Result<(Vec<Entry>, Vec<Note>), Error> {
    let mut entries = Vec::new();
    let mut notes = Vec::new();
    for (key, path) in list(root)? {
        match read_text(&path) {
            Ok(Some(text)) => entries.push(Entry { key, text }),
            Ok(None) => {
                tracing::warn!(path = %path.display(), "a key is not readable as a setting");
                notes.push(Note::UnreadableKey {
                    id: key.id,
                    key: key.key,
                });
            }
            Err(why) => return Err(Error::Io(path, why)),
        }
    }
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    Ok((entries, notes))
}

/// The keys under a directory of configs, with their files.
pub fn list(root: &Path) -> Result<Vec<(Key, PathBuf)>, Error> {
    let mut found = Vec::new();
    for (id, dir) in children(root)? {
        if !rules::is_ours(&id) || !rules::is_name(&id) || !dir.is_dir() {
            continue;
        }
        for (name, dir) in children(&dir)? {
            let Some(version) = name.strip_prefix('v').and_then(|n| n.parse().ok()) else {
                continue;
            };
            if !dir.is_dir() {
                continue;
            }
            for (key, path) in children(&dir)? {
                if rules::is_name(&key) && rules::is_included(&id, &key) && path.is_file() {
                    let id = id.clone();
                    found.push((Key { id, version, key }, path));
                }
            }
        }
    }
    Ok(found)
}

/// What is in a directory, by name. A directory that is not there is empty.
fn children(dir: &Path) -> Result<Vec<(String, PathBuf)>, Error> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(why)
            if matches!(
                why.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(why) => return Err(Error::Io(dir.to_path_buf(), why)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(at(dir))?;
        if let Ok(name) = entry.file_name().into_string() {
            found.push((name, entry.path()));
        }
    }
    Ok(found)
}

/// The text of a key, or nothing if it is not one.
fn read_text(path: &Path) -> io::Result<Option<String>> {
    if fs::metadata(path)?.len() > limits::KEY {
        return Ok(None);
    }
    Ok(String::from_utf8(fs::read(path)?)
        .ok()
        .filter(|text| is_ron(text)))
}

/// Writes a key the way its component would, so that whoever watches it sees the change.
pub fn write(dirs: &Dirs, entry: &Entry) -> Result<(), Error> {
    let value = RawValue::from_ron(&entry.text)
        .map_err(|why| Error::Damaged(format!("{}: {why}", entry.key.path())))?;
    let Key { id, version, key } = &entry.key;
    Config::with_custom_path(id, *version, dirs.config.clone())?.set(key, value)?;
    Ok(())
}
