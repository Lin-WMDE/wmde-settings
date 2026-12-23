//! Archives kept on this machine, to go back to.

use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::collect::{self, Exported};
use crate::manifest::Kind;
use crate::version::Version;
use crate::{Dirs, Error, Note, apply, archive, at};

pub use crate::apply::restore;

/// How many snapshots made before imports are kept. Those the user made stay until removed.
const KEPT: usize = 5;

/// A snapshot, as its own list describes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub path: PathBuf,
    /// UTC, ISO 8601.
    pub created: String,
    pub kind: Kind,
}

pub(crate) fn dir(dirs: &Dirs) -> PathBuf {
    dirs.own_data().join("snapshots")
}

/// The directory of the snapshots, closed to other users: passwords in addresses are kept there.
pub(crate) fn make_dir(dirs: &Dirs) -> Result<PathBuf, Error> {
    let dir = dir(dirs);
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent).map_err(at(parent))?;
    }
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(why) if why.kind() == io::ErrorKind::AlreadyExists => {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(at(&dir))?;
        }
        Err(why) => return Err(Error::Io(dir, why)),
    }
    Ok(dir)
}

/// Keeps the current settings as a snapshot of the user. Returns what did not go in.
pub fn create(dirs: &Dirs, stack: Version) -> Result<Vec<Note>, Error> {
    let _lock = apply::lock(dirs)?;
    Ok(make(dirs, stack, Kind::Snapshot)?.1.notes)
}

pub(crate) fn make(dirs: &Dirs, stack: Version, kind: Kind) -> Result<(PathBuf, Exported), Error> {
    let dir = make_dir(dirs)?;
    let now = jiff::Timestamp::now().strftime("%Y-%m-%dT%H-%M-%S%.3fZ");
    let mut path = dir.join(format!("{now}.zip"));
    let mut nth = 2;
    while path.exists() {
        path = dir.join(format!("{now}-{nth}.zip"));
        nth += 1;
    }
    let written = collect::write(dirs, stack, kind, &path)?;
    Ok((path, written))
}

/// The snapshots, the newest first. One that cannot be read is not shown.
pub fn list(dirs: &Dirs) -> Result<Vec<Snapshot>, Error> {
    let dir = dir(dirs);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(why) => return Err(Error::Io(dir, why)),
    };
    let mut snapshots = Vec::new();
    for entry in entries {
        let path = entry.map_err(at(&dir))?.path();
        if path.extension().is_none_or(|extension| extension != "zip") {
            continue;
        }
        match archive::peek(&path) {
            Ok(manifest) => snapshots.push(Snapshot {
                path,
                created: manifest.created,
                kind: manifest.kind,
            }),
            Err(why) => tracing::warn!(%why, path = %path.display(), "not a snapshot"),
        }
    }
    snapshots.sort_by(|a, b| (&b.created, &b.path).cmp(&(&a.created, &a.path)));
    Ok(snapshots)
}

/// Removes a snapshot for good.
pub fn remove(snapshot: &Snapshot) -> Result<(), Error> {
    fs::remove_file(&snapshot.path).map_err(at(&snapshot.path))
}

/// Removes what a process that was killed left half done. A day is longer than any import takes.
pub(crate) fn sweep(dirs: &Dirs) {
    let old = |path: &Path| -> io::Result<bool> {
        let age = fs::symlink_metadata(path)?.modified()?.elapsed();
        Ok(age.is_ok_and(|age| age > Duration::from_hours(24)))
    };
    for (dir, prefix) in [
        (dirs.own_data(), archive::ASIDE),
        (dir(dirs), collect::UNFINISHED),
    ] {
        // Most users have neither directory.
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if !entry.file_name().to_string_lossy().starts_with(prefix)
                || !old(&path).unwrap_or(false)
            {
                continue;
            }
            let removed = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(why) = removed {
                tracing::warn!(%why, path = %path.display(), "a leftover is not removed");
            }
        }
    }
}

/// Drops the oldest snapshots made before imports. Spared are the one just gone back to and the
/// one just made: with the clock set back it may look like the oldest.
pub(crate) fn prune(dirs: &Dirs, spared: &[&Path]) {
    let snapshots = match list(dirs) {
        Ok(snapshots) => snapshots,
        Err(why) => {
            tracing::warn!(%why, "old snapshots are not removed");
            return;
        }
    };
    for snapshot in snapshots
        .iter()
        .filter(|snapshot| snapshot.kind == Kind::BeforeImport)
        .skip(KEPT)
        .filter(|snapshot| !spared.contains(&snapshot.path.as_path()))
    {
        if let Err(why) = remove(snapshot) {
            tracing::warn!(%why, "an old snapshot is not removed");
        }
    }
}
