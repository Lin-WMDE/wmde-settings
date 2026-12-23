//! Reading an archive. All of it is checked before anything of it is used.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use tempfile::TempDir;
use zip::ZipArchive;

use crate::commands::{self, Command};
use crate::keys::{self, Entry};
use crate::manifest::{self, Head, Key, Kind, Manifest};
use crate::migrations::{self, MIGRATIONS};
use crate::pictures::{self, Unpacked};
use crate::text::Unpacker;
use crate::version::Version;
use crate::{Dirs, Error, Note, at, limits, rules};

/// The greatest version a config can plausibly have.
const MAX_CONFIG_VERSION: u64 = 1_000;

/// What the directories with unpacked pictures begin with.
pub const ASIDE: &str = ".settings-import-";

/// An archive that was read and checked. Its pictures are unpacked aside and go away with it.
#[derive(Debug)]
pub struct Archive {
    pub kind: Kind,
    /// The version of WMDE that made it.
    pub stack: Version,
    /// UTC, ISO 8601.
    pub created: String,
    /// What the archive holds and is not taken from it.
    pub notes: Vec<Note>,
    /// Empty for a snapshot of this machine.
    pub(crate) commands: Vec<Command>,
    pub(crate) left_out: Vec<Key>,
    /// Their texts still have the tokens.
    pub(crate) entries: Vec<Entry>,
    pub(crate) pictures: Vec<Unpacked>,
    _aside: TempDir,
}

fn damaged(reason: impl Into<String>) -> Error {
    Error::Damaged(reason.into())
}

/// Reads a file from elsewhere, made by this version of the stack or an older one.
pub fn open(dirs: &Dirs, stack: Version, path: &Path) -> Result<Archive, Error> {
    let (mut archive, here) = read(dirs, stack, path)?;
    archive.commands = commands::all(&here)?;
    Ok(archive)
}

/// Reads a snapshot. Its commands were here before, so nothing about them stops it from coming
/// back.
pub fn open_own(dirs: &Dirs, stack: Version, path: &Path) -> Result<Archive, Error> {
    Ok(read(dirs, stack, path)?.0)
}

/// Reads and checks an archive. Its settings come twice: as they are in it, and in terms of this
/// machine.
fn read(dirs: &Dirs, stack: Version, path: &Path) -> Result<(Archive, Vec<Entry>), Error> {
    let mut files = Files::open(path)?;
    let manifest = files.manifest(stack)?;
    let made_by = parse_version(&manifest.stack)?;
    check_list(&manifest, &files.names)?;

    // Next to where the pictures will stay, so that the disk is the same.
    let own_data = dirs.own_data();
    fs::create_dir_all(&own_data).map_err(at(&own_data))?;
    let aside = tempfile::Builder::new()
        .prefix(ASIDE)
        .tempdir_in(&own_data)
        .map_err(at(&own_data))?;
    let pictures = files.pictures(&manifest, dirs, aside.path())?;
    let mut entries = files.keys(&manifest)?;

    // Every token has to be known. What the pictures stand for comes later, their places do now.
    let places = pictures::known_places(&pictures)
        .into_iter()
        .map(|place| (place.clone(), place))
        .collect();
    let mut tokens = Unpacker::new(
        &dirs.home.to_string_lossy(),
        &dirs.runtime.to_string_lossy(),
        places,
    );
    let mut here = Vec::with_capacity(entries.len());
    for entry in &entries {
        let text = tokens
            .text(&entry.text, pictures::is_about(&entry.key.id))
            .map_err(|why| damaged(format!("{}: {why}", entry.key.path())))?;
        here.push(Entry {
            key: entry.key.clone(),
            text,
        });
    }

    migrations::migrate(&mut entries, made_by, MIGRATIONS);
    migrations::migrate(&mut here, made_by, MIGRATIONS);
    let mut notes = Vec::new();
    let mut included = |entry: &Entry| {
        let included = rules::is_included(&entry.key.id, &entry.key.key);
        if !included {
            notes.push(Note::ExcludedKey {
                id: entry.key.id.clone(),
                key: entry.key.key.clone(),
            });
        }
        included
    };
    entries.retain(&mut included);
    here.retain(|entry| rules::is_included(&entry.key.id, &entry.key.key));

    let archive = Archive {
        kind: manifest.kind,
        stack: made_by,
        created: manifest.created,
        notes,
        commands: Vec::new(),
        left_out: manifest.left_out,
        entries,
        pictures,
        _aside: aside,
    };
    Ok((archive, here))
}

/// Reads the list of an archive and none of the rest.
pub fn peek(path: &Path) -> Result<Manifest, Error> {
    let text = Files::open(path)?.list()?;
    ron::from_str(&text).map_err(|why| damaged(format!("the manifest: {why}")))
}

/// The files of an archive, by their names in it.
struct Files {
    zip: ZipArchive<File>,
    names: BTreeMap<String, usize>,
}

impl Files {
    fn open(path: &Path) -> Result<Self, Error> {
        let file = File::open(path).map_err(at(path))?;
        let mut zip = ZipArchive::new(file).map_err(|why| match why {
            zip::result::ZipError::Io(why) if why.kind() != io::ErrorKind::UnexpectedEof => {
                Error::Io(path.to_path_buf(), why)
            }
            _ => Error::NotSettings,
        })?;
        if zip.len() > limits::ENTRIES {
            return Err(damaged("it holds too many files"));
        }
        if zip.has_duplicate_names() {
            return Err(damaged("a name is there twice"));
        }
        let names = names(&mut zip)?;
        Ok(Self { zip, names })
    }

    fn manifest(&mut self, stack: Version) -> Result<Manifest, Error> {
        let text = self.list()?;
        // What a newer version writes may not read as a list of this one, so its version goes
        // first.
        let head: Head =
            ron::from_str(&text).map_err(|why| damaged(format!("the manifest: {why}")))?;
        if parse_version(&head.stack)? > stack || head.format > manifest::FORMAT {
            return Err(Error::Newer(head.stack));
        }
        if head.format == 0 {
            return Err(damaged("the manifest is of format 0"));
        }
        ron::from_str(&text).map_err(|why| damaged(format!("the manifest: {why}")))
    }

    fn list(&mut self) -> Result<String, Error> {
        let mut left = limits::MANIFEST;
        self.text(manifest::NAME, &mut left)
    }

    fn keys(&mut self, manifest: &Manifest) -> Result<Vec<Entry>, Error> {
        let mut left = limits::KEYS;
        let mut entries = Vec::with_capacity(manifest.keys.len());
        for key in &manifest.keys {
            let path = key.path();
            let allowed = left.min(limits::KEY);
            let mut own = allowed;
            let text = self.text(&path, &mut own)?;
            left -= allowed - own;
            if !keys::is_ron(&text) {
                return Err(damaged(format!("not a setting: {path}")));
            }
            entries.push(Entry {
                key: key.clone(),
                text,
            });
        }
        Ok(entries)
    }

    fn pictures(
        &mut self,
        manifest: &Manifest,
        dirs: &Dirs,
        aside: &Path,
    ) -> Result<Vec<Unpacked>, Error> {
        let paths = Unpacker::new(
            &dirs.home.to_string_lossy(),
            &dirs.runtime.to_string_lossy(),
            BTreeMap::new(),
        );
        let mut left = limits::PICTURES;
        let mut pictures = Vec::with_capacity(manifest.files.len());
        for (index, file) in manifest.files.iter().enumerate() {
            let source = paths
                .string(&file.source)
                .map_err(|why| damaged(format!("{}: {why}", file.path)))?;
            let to = aside.join(index.to_string());
            let mut out = File::create_new(&to).map_err(at(&to))?;
            self.copy(&file.path, &mut out, &mut left)?;
            pictures.push(Unpacked {
                place: place_of(&file.path).unwrap_or_default().to_owned(),
                source: source.into(),
                file: to,
            });
        }
        Ok(pictures)
    }

    fn text(&mut self, name: &str, left: &mut u64) -> Result<String, Error> {
        let mut bytes = Vec::new();
        self.copy(name, &mut bytes, left)?;
        String::from_utf8(bytes).map_err(|_| damaged(format!("not a text: {name}")))
    }

    /// Unpacks one file, no further than `left` goes. Reading to the end also checks its sum.
    fn copy(&mut self, name: &str, out: &mut impl io::Write, left: &mut u64) -> Result<(), Error> {
        let index = *self
            .names
            .get(name)
            .ok_or_else(|| damaged(format!("a file is missing: {name}")))?;
        let mut entry = self
            .zip
            .by_index(index)
            .map_err(|why| damaged(format!("{name}: {why}")))?;
        let written = io::copy(&mut entry.by_ref().take(left.saturating_add(1)), out).map_err(
            |why| match why.kind() {
                io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                    Error::Io(name.into(), why)
                }
                _ => damaged(format!("{name}: {why}")),
            },
        )?;
        *left = left
            .checked_sub(written)
            .ok_or_else(|| damaged(format!("it is too large at {name}")))?;
        Ok(())
    }
}

/// The names in the archive, without the folder all of them are in: an archive a person unpacked
/// and packed again may have everything in one.
fn names(zip: &mut ZipArchive<File>) -> Result<BTreeMap<String, usize>, Error> {
    let mut names = BTreeMap::new();
    for index in 0..zip.len() {
        let entry = zip
            .by_index_raw(index)
            .map_err(|why| damaged(why.to_string()))?;
        let name = entry
            .name()
            .map_err(|why| damaged(why.to_string()))?
            .into_owned();
        if entry.is_symlink() {
            return Err(damaged(format!("it holds a link: {name:?}")));
        }
        if !is_plain(name.strip_suffix('/').unwrap_or(&name)) {
            return Err(damaged(format!("it holds an unusable path: {name:?}")));
        }
        if !entry.is_dir() {
            names.insert(name, index);
        }
    }

    let roots: Vec<&str> = names
        .keys()
        .filter_map(|name| name.strip_suffix(manifest::NAME))
        .filter(|root| root.is_empty() || root.find('/') == Some(root.len() - 1))
        .collect();
    let root = match roots.as_slice() {
        [] => return Err(Error::NotSettings),
        [root] => (*root).to_owned(),
        _ => return Err(damaged("it holds more than one manifest")),
    };
    names
        .into_iter()
        .map(|(name, index)| match name.strip_prefix(root.as_str()) {
            Some(name) => Ok((name.to_owned(), index)),
            None => Err(damaged(format!(
                "a file is outside of its folder: {name:?}"
            ))),
        })
        .collect()
}

/// Whether a path stays inside and is written the only way it can be.
pub fn is_plain(path: &str) -> bool {
    path.split('/').all(|part| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && !part.chars().any(|ch| ch.is_control() || ch == '\\')
    })
}

fn parse_version(text: &str) -> Result<Version, Error> {
    text.parse()
        .map_err(|_| damaged(format!("not a version: {text:?}")))
}

/// Where a picture is under `data/`.
fn place_of(path: &str) -> Option<&str> {
    path.strip_prefix(manifest::DATA)?.strip_prefix('/')
}

/// The list and the archive hold the same files, each of them once and under a name it can have.
fn check_list(manifest: &Manifest, names: &BTreeMap<String, usize>) -> Result<(), Error> {
    let mut listed = BTreeSet::from([manifest::NAME.to_owned()]);
    for key in &manifest.keys {
        let path = key.path();
        if !rules::is_ours(&key.id)
            || !rules::is_name(&key.id)
            || !rules::is_name(&key.key)
            || !(1..=MAX_CONFIG_VERSION).contains(&key.version)
        {
            return Err(damaged(format!("not a key of WMDE: {path:?}")));
        }
        if !listed.insert(path) {
            return Err(damaged("the manifest names a key twice"));
        }
    }
    for file in &manifest.files {
        if !place_of(&file.path).is_some_and(pictures::is_place) {
            return Err(damaged(format!("not a picture: {:?}", file.path)));
        }
        if !listed.insert(file.path.clone()) {
            return Err(damaged("the manifest names a file twice"));
        }
    }
    if let Some(name) = names.keys().find(|name| !listed.contains(*name)) {
        return Err(damaged(format!("a file is not in the manifest: {name:?}")));
    }
    if let Some(name) = listed.iter().find(|name| !names.contains_key(*name)) {
        return Err(damaged(format!("a file is missing: {name:?}")));
    }
    Ok(())
}

impl Archive {
    /// The commands of the archive this machine does not have yet.
    pub fn new_commands(&self, dirs: &Dirs) -> Result<Vec<Command>, Error> {
        commands::new_ones(dirs, &self.commands)
    }
}
