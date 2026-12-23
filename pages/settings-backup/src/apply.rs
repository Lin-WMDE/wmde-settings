//! Putting an archive in place of the current settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::adapt::{self, Machine};
use crate::archive::{self, Archive};
use crate::commands::{self, Command};
use crate::keys::{self, Entry};
use crate::manifest::{Key, Kind};
use crate::pictures::{self, Placed};
use crate::text::Unpacker;
use crate::version::Version;
use crate::{Dirs, Error, Note, at, rules, snapshots};

/// Names the snapshot an unfinished import goes back to. It is there only while one runs.
const MARKER: &str = ".importing";
const LOCK: &str = ".lock";

/// What came of an import.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub notes: Vec<Note>,
    /// Settings went back to their defaults, which some running programs notice only when they
    /// start.
    pub defaults: bool,
}

/// Puts the settings of a file in place of the current ones, except for the refused commands.
///
/// The settings are replaced and not merged: one the file does not have goes back to its default.
/// What was here before is kept as a snapshot, and comes back if anything fails.
pub fn import(
    dirs: &Dirs,
    stack: Version,
    archive: &Archive,
    machine: &Machine,
    refused: &[Command],
) -> Result<Report, Error> {
    let _lock = lock(dirs)?;
    let mut ready = Ready::new(dirs, archive)?;
    let prepared = commands::refuse(&mut ready.entries, refused);
    if let Err(why) = prepared {
        ready.placed.undo();
        return Err(why);
    }
    let mut notes = archive.notes.clone();
    notes.extend(adapt::adapt(&mut ready.entries, dirs, machine));
    let defaults = ready.apply(dirs, stack, None)?;
    // The looks were brought from where these had run. Here they would take them for old ones.
    if let Err(why) = cosmic_theme_bundle_config::mark_migrated(&dirs.state.join("wmde")) {
        tracing::warn!(%why, "the themes will be migrated once more");
    }
    Ok(Report { notes, defaults })
}

/// Goes back to a snapshot, keeping what is here now as another one.
pub fn restore(dirs: &Dirs, stack: Version, snapshot: &Path) -> Result<Report, Error> {
    let _lock = lock(dirs)?;
    let archive = archive::open(dirs, stack, snapshot)?;
    let defaults = Ready::new(dirs, &archive)?.apply(dirs, stack, Some(snapshot))?;
    Ok(Report {
        notes: archive.notes.clone(),
        defaults,
    })
}

/// Undoes an import the machine or the program did not live to finish. Returns nothing if there
/// was none.
pub fn recover(dirs: &Dirs, stack: Version) -> Option<Result<(), Error>> {
    snapshots::sweep(dirs);
    let marker = snapshots::dir(dirs).join(MARKER);
    if !marker.exists() {
        return None;
    }
    // An import that is running has the lock, and is not unfinished.
    let _lock = lock(dirs).ok()?;
    let undone = (|| {
        let name = fs::read_to_string(&marker).map_err(at(&marker))?;
        if name.contains('/') || name.is_empty() || name.starts_with('.') {
            return Err(Error::Damaged(
                "the mark of an import names no file".to_owned(),
            ));
        }
        undo(dirs, stack, &snapshots::dir(dirs).join(name))
    })();
    // A snapshot that cannot be used now will not be usable later.
    if let Err(why) = fs::remove_file(&marker) {
        tracing::error!(%why, "the mark of an unfinished import is still there");
    }
    Some(undone)
}

/// One import at a time, over all programs. The lock ends with the file.
pub fn lock(dirs: &Dirs) -> Result<File, Error> {
    let dir = snapshots::make_dir(dirs)?;
    let path = dir.join(LOCK);
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(at(&path))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::Busy),
        Err(TryLockError::Error(why)) => Err(Error::Io(path, why)),
    }
}

/// The settings of an archive in terms of this machine, with the pictures already in place.
struct Ready {
    entries: Vec<Entry>,
    placed: Placed,
}

impl Ready {
    fn new(dirs: &Dirs, archive: &Archive) -> Result<Self, Error> {
        let unpacker = |files| {
            Unpacker::new(
                &dirs.home.to_string_lossy(),
                &dirs.runtime.to_string_lossy(),
                files,
            )
        };
        let unpack = |tokens: &mut Unpacker| {
            archive
                .entries
                .iter()
                .map(|entry| {
                    let text = tokens
                        .text(&entry.text, pictures::is_about(&entry.key.id))
                        .map_err(|why| Error::Damaged(format!("{}: {why}", entry.key.path())))?;
                    Ok(Entry {
                        key: entry.key.clone(),
                        text,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()
        };

        // Once to learn which pictures the settings use, once with where they went.
        let mut tokens = unpacker(
            pictures::known_places(&archive.pictures)
                .into_iter()
                .map(|place| (place.clone(), place))
                .collect::<BTreeMap<_, _>>(),
        );
        unpack(&mut tokens)?;
        let placed = pictures::place(dirs, &archive.pictures, &tokens.used)?;
        match unpack(&mut unpacker(placed.paths.clone())) {
            Ok(entries) => Ok(Self { entries, placed }),
            Err(why) => {
                placed.undo();
                Err(why)
            }
        }
    }

    /// Keeps the current settings, then replaces them. Returns whether some became defaults.
    fn apply(self, dirs: &Dirs, stack: Version, source: Option<&Path>) -> Result<bool, Error> {
        let snapshot = match snapshots::make(dirs, stack, Kind::BeforeImport)
            .and_then(|snapshot| mark(dirs, &snapshot).map(|()| snapshot))
        {
            Ok(snapshot) => snapshot,
            Err(why) => {
                self.placed.undo();
                return Err(why);
            }
        };
        let marker = snapshots::dir(dirs).join(MARKER);
        match replace(dirs, &self.entries) {
            Ok(defaults) => {
                fs::remove_file(&marker).map_err(at(&marker))?;
                snapshots::prune(dirs, source);
                Ok(defaults)
            }
            Err(why) => {
                tracing::error!(%why, "the import failed, going back");
                self.placed.undo();
                if let Err(undo) = undo(dirs, stack, &snapshot) {
                    // With the mark there, the next start tries again.
                    return Err(Error::NotUndone {
                        import: Box::new(why),
                        undo: Box::new(undo),
                    });
                }
                fs::remove_file(&marker).map_err(at(&marker))?;
                Err(Error::Undone(Box::new(why)))
            }
        }
    }
}

/// Writes down what to go back to, before the first setting changes.
fn mark(dirs: &Dirs, snapshot: &Path) -> Result<(), Error> {
    let marker = snapshots::dir(dirs).join(MARKER);
    let name = snapshot.file_name().unwrap_or_default().to_string_lossy();
    (|| -> io::Result<()> {
        let mut file = File::create(&marker)?;
        file.write_all(name.as_bytes())?;
        file.sync_all()
    })()
    .map_err(at(marker))
}

fn undo(dirs: &Dirs, stack: Version, snapshot: &Path) -> Result<(), Error> {
    let archive = archive::open(dirs, stack, snapshot)?;
    replace(dirs, &Ready::new(dirs, &archive)?.entries)?;
    Ok(())
}

/// Makes the settings of the user these and no others. New values go first, so that a program
/// reading in between sees one of the two and not a default. Keys archives do not hold stay.
fn replace(dirs: &Dirs, entries: &[Entry]) -> Result<bool, Error> {
    let there: BTreeMap<Key, PathBuf> = keys::list(&dirs.keys())?.into_iter().collect();
    let mut kept = BTreeSet::new();
    for entry in entries {
        debug_assert!(rules::is_included(&entry.key.id, &entry.key.key));
        kept.insert(&entry.key);
        // Every write is news to the programs watching, so what is the same is not written.
        let same = there
            .get(&entry.key)
            .and_then(|path| fs::read(path).ok())
            .is_some_and(|text| text == entry.text.as_bytes());
        if !same {
            keys::write(dirs, entry)?;
        }
    }
    let mut defaults = false;
    for (key, path) in &there {
        if !kept.contains(key) {
            fs::remove_file(path).map_err(at(path))?;
            defaults = true;
        }
    }
    Ok(defaults)
}
