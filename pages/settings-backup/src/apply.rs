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

/// Names the snapshot an unfinished import goes back to. It is there only while one runs. Every
/// failed attempt to go back adds an empty line.
const MARKER: &str = ".importing";
/// Holds whether an unfinished import was undone, until the user is told.
const NEWS: &str = ".recovered";
const LOCK: &str = ".lock";

/// How many starts try to go back. A failure that lasts would otherwise take away what the user
/// changed since, each time.
const ATTEMPTS: usize = 3;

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
    let applied = ready.apply(dirs, stack, None)?;
    // The looks were brought from where these had run. Here they would take them for old ones.
    if let Err(why) = cosmic_theme_bundle_config::mark_migrated(&dirs.state.join("wmde")) {
        tracing::warn!(%why, "the themes will be migrated once more");
    }
    Ok(applied.report(notes))
}

/// Goes back to a snapshot, keeping what is here now as another one.
pub fn restore(dirs: &Dirs, stack: Version, snapshot: &Path) -> Result<Report, Error> {
    let _lock = lock(dirs)?;
    let archive = archive::open_own(dirs, stack, snapshot)?;
    let applied = Ready::new(dirs, &archive)?.apply(dirs, stack, Some(snapshot))?;
    Ok(applied.report(archive.notes.clone()))
}

/// Undoes an import the machine or the program did not live to finish. Returns nothing if there
/// was none. What is here now is kept as one more snapshot: the user may have gone on with it.
pub fn recover(dirs: &Dirs, stack: Version) -> Option<Result<(), Error>> {
    snapshots::sweep(dirs);
    let marker = snapshots::dir(dirs).join(MARKER);
    if !marker.exists() {
        return None;
    }
    // An import that is running has the lock, and is not unfinished.
    let _lock = lock(dirs).ok()?;
    let text = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(why) => return Some(Err(Error::Io(marker, why))),
    };
    let snapshot = snapshots::dir(dirs).join(text.trim_end_matches('\n'));
    let undone = (|| {
        if snapshot.parent() != marker.parent() || !snapshot.is_file() {
            return Err(Error::Damaged(
                "the mark of an import names no snapshot".to_owned(),
            ));
        }
        let archive = archive::open_own(dirs, stack, &snapshot)?;
        let (now, _) = snapshots::make(dirs, stack, Kind::BeforeImport)?;
        undo(dirs, &archive)?;
        snapshots::prune(dirs, &[&snapshot, &now]);
        Ok(())
    })();
    // Before the mark goes: with neither of the two nobody would learn of this.
    let news = snapshots::dir(dirs).join(NEWS);
    if let Err(why) = fs::write(&news, undone.is_ok().to_string()) {
        tracing::error!(%why, "only this start tells of the unfinished import");
    }
    let attempts = text.matches('\n').count() + 1;
    let marked = match &undone {
        // The disk may have room at the next start.
        Err(Error::Io(..) | Error::Config(_) | Error::TooMuch(_)) if attempts < ATTEMPTS => {
            File::options()
                .append(true)
                .open(&marker)
                .and_then(|mut file| file.write_all(b"\n"))
        }
        // A snapshot that cannot be used now will not be usable later.
        Ok(()) | Err(_) => fs::remove_file(&marker),
    };
    if let Err(why) = marked {
        tracing::error!(%why, "the mark of an unfinished import stays as it is");
    }
    Some(undone)
}

/// Whether the last unfinished import was undone, if there was one the user was not told of yet.
#[must_use]
pub fn news(dirs: &Dirs) -> Option<bool> {
    let path = snapshots::dir(dirs).join(NEWS);
    match fs::read_to_string(&path) {
        Ok(text) => text.parse().ok(),
        Err(why) => {
            if why.kind() != io::ErrorKind::NotFound {
                tracing::error!(%why, path = %path.display(), "how an import ended is not known");
            }
            None
        }
    }
}

/// The user was told of the unfinished import.
pub fn told(dirs: &Dirs) {
    let path = snapshots::dir(dirs).join(NEWS);
    if let Err(why) = fs::remove_file(&path)
        && why.kind() != io::ErrorKind::NotFound
    {
        tracing::error!(%why, path = %path.display(), "the user will be told once more");
    }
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

/// What replacing the settings did beside that.
struct Applied {
    /// Some settings became defaults.
    defaults: bool,
    /// What is here now, could not go into the snapshot, and so stayed.
    untouched: Vec<Key>,
}

impl Applied {
    fn report(self, mut notes: Vec<Note>) -> Report {
        notes.extend(self.untouched.into_iter().map(|key| Note::UntouchedKey {
            id: key.id,
            key: key.key,
        }));
        Report {
            notes,
            defaults: self.defaults,
        }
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

    /// Keeps the current settings, then replaces them.
    fn apply(self, dirs: &Dirs, stack: Version, source: Option<&Path>) -> Result<Applied, Error> {
        let (snapshot, untouched) = match snapshots::make(dirs, stack, Kind::BeforeImport)
            .and_then(|(snapshot, kept)| mark(dirs, &snapshot).map(|()| (snapshot, kept.left_out)))
        {
            Ok(made) => made,
            Err(why) => {
                self.placed.undo();
                return Err(why);
            }
        };
        let marker = snapshots::dir(dirs).join(MARKER);
        match replace(dirs, &self.entries, &untouched) {
            Ok(defaults) => {
                fs::remove_file(&marker).map_err(at(&marker))?;
                let spared: Vec<&Path> = source.into_iter().chain([snapshot.as_path()]).collect();
                snapshots::prune(dirs, &spared);
                Ok(Applied {
                    defaults,
                    untouched,
                })
            }
            Err(why) => {
                tracing::error!(%why, "the import failed, going back");
                self.placed.undo();
                let undone = archive::open_own(dirs, stack, &snapshot)
                    .and_then(|archive| undo(dirs, &archive));
                if let Err(undo) = undone {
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

fn undo(dirs: &Dirs, snapshot: &Archive) -> Result<(), Error> {
    let ready = Ready::new(dirs, snapshot)?;
    replace(dirs, &ready.entries, &snapshot.left_out)?;
    Ok(())
}

/// Makes the settings of the user these and no others. New values go first, so that a program
/// reading in between sees one of the two and not a default. Keys archives do not hold stay, and
/// so do the `untouched`: no snapshot has them, so they could not come back. Returns whether some
/// settings became defaults.
fn replace(dirs: &Dirs, entries: &[Entry], untouched: &[Key]) -> Result<bool, Error> {
    let there: BTreeMap<Key, PathBuf> = keys::list(&dirs.keys())?.into_iter().collect();
    let mut kept: BTreeSet<&Key> = untouched.iter().collect();
    for entry in entries {
        debug_assert!(rules::is_included(&entry.key.id, &entry.key.key));
        if untouched.contains(&entry.key) {
            continue;
        }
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
