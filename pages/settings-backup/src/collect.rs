//! Writing an archive.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::commands;
use crate::keys::{self, Entry};
use crate::manifest::{self, Carried, FileKind, Key, Kind, Manifest};
use crate::pictures::{self, Picture, Pictures};
use crate::text::Packer;
use crate::version::Version;
use crate::{Dirs, Error, Note, at, limits};

/// What the archives still being written begin with.
pub const UNFINISHED: &str = ".wmde-settings-";

/// What came of an export.
#[derive(Debug)]
pub struct Exported {
    pub notes: Vec<Note>,
    pub(crate) left_out: Vec<Key>,
}

/// Writes the settings to a file to be carried away: with every picture, and without passwords.
pub fn export(dirs: &Dirs, stack: Version, target: &Path) -> Result<Exported, Error> {
    write(dirs, stack, Kind::Export, target)
}

pub fn write(dirs: &Dirs, stack: Version, kind: Kind, target: &Path) -> Result<Exported, Error> {
    // A snapshot never leaves the machine: the pictures of a slideshow stay where they are, and
    // without the passwords going back to it would lose them.
    let leaves = kind == Kind::Export;
    let (entries, mut left_out) = keys::read(dirs)?;
    let mut notes = Vec::new();
    let pictures = pictures::collect(dirs, &entries, leaves);
    notes.extend(pictures.notes.iter().cloned());

    let mut packer = Packer::new(
        &dirs.home.to_string_lossy(),
        &dirs.runtime.to_string_lossy(),
        leaves,
    )
    .with_files(pictures.places.clone());
    let mut size = 0;
    let mut kept = Vec::with_capacity(entries.len());
    for mut entry in entries {
        match packer.text(&entry.text, pictures::is_about(&entry.key.id)) {
            // The tokens may be longer than what they stand for. A key with commands its
            // component cannot read is not in effect here, and an import would refuse it.
            Ok(text) if text.len() as u64 <= limits::KEY && commands::is_readable(&entry) => {
                size += text.len() as u64;
                entry.text = text;
                kept.push(entry);
            }
            Ok(_) | Err(_) => left_out.push(entry.key),
        }
    }
    left_out.sort();
    notes.extend(left_out.iter().map(|key| Note::UnreadableKey {
        id: key.id.clone(),
        key: key.key.clone(),
    }));
    if packer.passwords > 0 {
        notes.push(Note::PasswordsRemoved(packer.passwords));
    }
    if size > limits::KEYS || kept.len() + pictures.files.len() + 1 > limits::ENTRIES {
        return Err(Error::TooMuch("settings"));
    }
    if leaves {
        // What no other machine would take.
        commands::all(&kept)?;
    }

    // A path of a file is not a setting, and has no address with a password in it.
    let mut paths = Packer::new(
        &dirs.home.to_string_lossy(),
        &dirs.runtime.to_string_lossy(),
        false,
    );
    let manifest = Manifest {
        format: manifest::FORMAT,
        stack: stack.to_string(),
        created: jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
        kind,
        keys: kept.iter().map(|entry| entry.key.clone()).collect(),
        left_out: left_out.clone(),
        files: pictures
            .files
            .iter()
            .map(|picture| Carried {
                kind: FileKind::Wallpaper,
                path: pictures::archive_path(&picture.place),
                source: paths.string(&picture.source.to_string_lossy()),
            })
            .collect(),
    };
    save(target, &manifest, &kept, &pictures)?;
    notes.sort();
    notes.dedup();
    Ok(Exported { notes, left_out })
}

/// Writes next to the target first: an archive is there whole or not at all. It is readable by
/// its owner only, which is how `tempfile` makes them.
fn save(
    target: &Path,
    manifest: &Manifest,
    entries: &[Entry],
    pictures: &Pictures,
) -> Result<(), Error> {
    let dir = target.parent().unwrap_or(Path::new("."));
    let file = tempfile::Builder::new()
        .prefix(UNFINISHED)
        .tempfile_in(dir)
        .map_err(at(dir))?;

    let written = write_zip(file.as_file(), manifest, entries, &pictures.files);
    if let Err(why) = written {
        return Err(why.for_file(target));
    }
    file.as_file().sync_all().map_err(at(target))?;
    file.persist(target)
        .map_err(|why| Error::Io(target.to_path_buf(), why.error))?;
    Ok(())
}

/// An error of the archive itself, or of one of the files that go in.
enum WriteError {
    Zip(io::Error),
    Source(Error),
}

impl WriteError {
    fn for_file(self, target: &Path) -> Error {
        match self {
            Self::Zip(why) => Error::Io(target.to_path_buf(), why),
            Self::Source(why) => why,
        }
    }
}

impl From<zip::result::ZipError> for WriteError {
    fn from(why: zip::result::ZipError) -> Self {
        Self::Zip(why.into())
    }
}

impl From<io::Error> for WriteError {
    fn from(why: io::Error) -> Self {
        Self::Zip(why)
    }
}

fn write_zip(
    file: &File,
    manifest: &Manifest,
    entries: &[Entry],
    pictures: &[Picture],
) -> Result<(), WriteError> {
    let mut zip = ZipWriter::new(file);
    let text = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o600);
    // Pictures are compressed already.
    let binary = text.compression_method(CompressionMethod::Stored);

    let list = ron::ser::to_string_pretty(manifest, ron::ser::PrettyConfig::new())
        .map_err(io::Error::other)?;
    zip.start_file(manifest::NAME, text)?;
    zip.write_all(list.as_bytes())?;
    for entry in entries {
        zip.start_file(entry.key.path(), text)?;
        zip.write_all(entry.text.as_bytes())?;
    }
    for picture in pictures {
        let source = &picture.source;
        let from = fs::File::open(source).map_err(|why| WriteError::Source(at(source)(why)))?;
        zip.start_file(pictures::archive_path(&picture.place), binary)?;
        // No more than was counted, should the file have grown since.
        io::copy(&mut from.take(picture.size), &mut zip)?;
    }
    zip.finish()?;
    Ok(())
}
