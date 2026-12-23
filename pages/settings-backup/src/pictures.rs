//! The wallpapers: which pictures an archive carries, and where they go on this machine.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::{Component, Path, PathBuf};

use cosmic_bg_config::{Entry as Background, Source};

use crate::keys::Entry;
use crate::manifest::{DATA, WALLPAPERS};
use crate::{Dirs, Error, Note, at, limits};

/// What the wallpaper daemon reads. Nothing else is taken out of an archive.
const EXTENSIONS: [&str; 9] = [
    "avif", "heif", "hdr", "jpeg", "jpg", "jxl", "png", "webp", "heic",
];

/// The wallpapers every WMDE has, under the directories of packages.
const SHIPPED: &str = "backgrounds/wmde";

pub fn is_picture(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// Whether a config of this id holds wallpapers: the live ones and those saved with a theme.
fn has_backgrounds(id: &str) -> bool {
    let under = |parent: &str| {
        id.strip_prefix(parent)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    under(cosmic_bg_config::NAME)
        || (under(cosmic_theme_bundle_config::NAME) && id.ends_with(".Background"))
}

/// Whether the settings of this id are about wallpapers, so that a path among them can be one the
/// archive carries.
pub fn is_about(id: &str) -> bool {
    has_backgrounds(id) || id == "fun.wmde.Settings.Wallpaper"
}

/// The picture or the folder of pictures a key shows as a wallpaper.
pub fn wallpaper(entry: &Entry) -> Option<PathBuf> {
    if !has_backgrounds(&entry.key.id) {
        return None;
    }
    match entry.value::<Background>()?.source {
        Source::Path(path) => Some(path),
        Source::Color(_) => None,
    }
}

/// A file on its way into an archive.
#[derive(Debug)]
pub struct Picture {
    pub source: PathBuf,
    /// Under `data/` of the archive.
    pub place: String,
    pub size: u64,
}

/// The pictures an archive carries.
#[derive(Debug, Default)]
pub struct Pictures {
    pub files: Vec<Picture>,
    /// For the texts: a path as a setting has it, and its place in the archive.
    pub places: BTreeMap<String, String>,
    pub notes: Vec<Note>,
}

/// Finds the pictures of the wallpapers. `folders` takes a slideshow along with its pictures.
pub fn collect(dirs: &Dirs, entries: &[Entry], folders: bool) -> Pictures {
    let mut found = Pictures::default();
    let mut left = limits::PICTURES;
    let wallpapers: BTreeSet<PathBuf> = entries.iter().filter_map(wallpaper).collect();
    for path in wallpapers {
        if dirs
            .system_data
            .iter()
            .any(|data| path.starts_with(data.join(SHIPPED)))
        {
            continue;
        }
        if path.is_dir() && !folders {
            continue;
        }
        let number = found.places.len() + 1;
        let Some((name, files)) = path
            .to_str()
            .zip(path.file_name().and_then(|name| name.to_str()))
            .and_then(|(text, name)| {
                let files = carried(&path, &format!("{WALLPAPERS}/{number}/{name}"), left)?;
                Some((text.to_owned(), files))
            })
        else {
            found.notes.push(Note::PictureNotCarried(path));
            continue;
        };
        left -= files.iter().map(|file| file.size).sum::<u64>();
        let place = path.file_name().unwrap_or_default().to_string_lossy();
        found
            .places
            .insert(name, format!("{WALLPAPERS}/{number}/{place}"));
        found.files.extend(files);
    }
    found
}

/// The files of one wallpaper, or nothing if they cannot all go.
fn carried(path: &Path, place: &str, left: u64) -> Option<Vec<Picture>> {
    let mut files = Vec::new();
    if path.is_dir() {
        for entry in walkdir::WalkDir::new(path)
            .follow_links(true)
            .sort_by_file_name()
        {
            // A broken link or a folder closed to the user is not a picture.
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() || !is_picture(entry.path()) {
                continue;
            }
            let inside = entry.path().strip_prefix(path).ok()?.to_str()?;
            files.push(Picture {
                source: entry.path().to_path_buf(),
                place: format!("{place}/{inside}"),
                size: entry.metadata().ok()?.len(),
            });
            if files.len() > limits::FOLDER {
                return None;
            }
        }
    } else if path.is_file() && is_picture(path) {
        files.push(Picture {
            source: path.to_path_buf(),
            place: place.to_owned(),
            size: path.metadata().ok()?.len(),
        });
    }
    let size = files
        .iter()
        .try_fold(0_u64, |sum, file| sum.checked_add(file.size))?;
    let names_travel = files.iter().all(|file| is_place(&file.place));
    (!files.is_empty() && size <= left && names_travel).then_some(files)
}

/// Whether a path under `data/` is one of a picture: `wallpapers/<number>/<name>...`.
pub fn is_place(place: &str) -> bool {
    let mut parts = place.split('/');
    let numbered = parts.next() == Some(WALLPAPERS)
        && parts.next().is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        });
    let mut depth = 0;
    let plain = parts.all(|part| {
        depth += 1;
        !part.is_empty() && part != "." && part != ".." && !part.chars().any(char::is_control)
    });
    numbered && plain && depth > 0 && is_picture(Path::new(place))
}

/// A picture taken out of an archive and not put anywhere yet.
#[derive(Debug)]
pub struct Unpacked {
    /// Under `data/` of the archive.
    pub place: String,
    /// Where it was on the machine the archive comes from, in terms of this one.
    pub source: PathBuf,
    pub file: PathBuf,
}

/// One wallpaper: a picture, or a folder of them.
struct Wallpaper<'a> {
    place: String,
    name: String,
    folder: bool,
    /// Its files, with their paths inside it.
    files: Vec<(&'a str, &'a Unpacked)>,
}

fn wallpapers(pictures: &[Unpacked]) -> Vec<Wallpaper<'_>> {
    let mut found: BTreeMap<String, Wallpaper<'_>> = BTreeMap::new();
    for picture in pictures {
        let mut parts = picture.place.splitn(4, '/');
        let (Some(root), Some(number), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let inside = parts.next();
        let place = format!("{root}/{number}/{name}");
        found
            .entry(place.clone())
            .or_insert_with(|| Wallpaper {
                place,
                name: name.to_owned(),
                folder: inside.is_some(),
                files: Vec::new(),
            })
            .files
            .push((inside.unwrap_or_default(), picture));
    }
    found.into_values().collect()
}

/// The places texts may name: every picture, and the folders of slideshows.
pub fn known_places(pictures: &[Unpacked]) -> BTreeSet<String> {
    let mut places: BTreeSet<String> = pictures
        .iter()
        .map(|picture| picture.place.clone())
        .collect();
    places.extend(wallpapers(pictures).into_iter().map(|one| one.place));
    places
}

/// Pictures put in place, to be taken back if the import fails.
#[derive(Debug, Default)]
pub struct Placed {
    /// A place in the archive, and the path it has here.
    pub paths: BTreeMap<String, String>,
    created: Vec<PathBuf>,
}

impl Placed {
    /// Removes what was created. Only for an import that did not happen.
    pub fn undo(&self) {
        for path in &self.created {
            let removed = if path.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            if let Err(why) = removed {
                tracing::warn!(%why, path = %path.display(), "a picture could not be taken back");
            }
        }
    }
}

/// Puts the pictures the settings use where they can stay. One that is already here, where it
/// was or from an earlier import, is used as it is.
pub fn place(dirs: &Dirs, pictures: &[Unpacked], used: &BTreeSet<String>) -> Result<Placed, Error> {
    let mut placed = Placed::default();
    let result = wallpapers(pictures)
        .iter()
        .filter(|one| {
            used.contains(&one.place)
                || one.files.iter().any(|(_, file)| used.contains(&file.place))
        })
        .try_for_each(|one| place_one(dirs, one, &mut placed));
    if let Err(why) = result {
        placed.undo();
        return Err(why);
    }
    Ok(placed)
}

fn place_one(dirs: &Dirs, one: &Wallpaper<'_>, placed: &mut Placed) -> Result<(), Error> {
    let target = match original(one) {
        Some(path) => path,
        None => installed(&dirs.own_data().join(WALLPAPERS), one, placed)?,
    };
    let mut add = |place: &str, path: &Path| -> Result<(), Error> {
        let path = path
            .to_str()
            .ok_or_else(|| Error::Damaged(format!("not a path of text: {}", path.display())))?;
        placed.paths.insert(place.to_owned(), path.to_owned());
        Ok(())
    };
    add(&one.place, &target)?;
    if one.folder {
        for (inside, file) in &one.files {
            add(&file.place, &target.join(inside))?;
        }
    }
    Ok(())
}

/// Where the wallpaper was, if it is still there and the same.
fn original(one: &Wallpaper<'_>) -> Option<PathBuf> {
    let (inside, first) = one.files.first()?;
    let root = if one.folder {
        let depth = Path::new(inside).components().count();
        first.source.ancestors().nth(depth)?.to_path_buf()
    } else {
        first.source.clone()
    };
    let plain = root.is_absolute()
        && !root
            .components()
            .any(|part| matches!(part, Component::ParentDir));
    (plain && holds(&root, one)).then_some(root)
}

/// Whether the wallpaper is at `path` with the same content.
fn holds(path: &Path, one: &Wallpaper<'_>) -> bool {
    one.files.iter().all(|(inside, file)| {
        let there = if one.folder {
            path.join(inside)
        } else {
            path.to_path_buf()
        };
        same_content(&there, &file.file).unwrap_or(false)
    })
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (meta_a, meta_b) = (fs::metadata(a)?, fs::metadata(b)?);
    if !meta_a.is_file() || !meta_b.is_file() || meta_a.len() != meta_b.len() {
        return Ok(false);
    }
    let mut a = BufReader::new(File::open(a)?);
    let mut b = BufReader::new(File::open(b)?);
    loop {
        let (from_a, from_b) = (a.fill_buf()?, b.fill_buf()?);
        let len = from_a.len().min(from_b.len());
        if len == 0 {
            return Ok(from_a.is_empty() && from_b.is_empty());
        }
        if from_a[..len] != from_b[..len] {
            return Ok(false);
        }
        a.consume(len);
        b.consume(len);
    }
}

/// Copies the wallpaper under `root`, next to one of the same name that is another picture.
fn installed(root: &Path, one: &Wallpaper<'_>, placed: &mut Placed) -> Result<PathBuf, Error> {
    fs::create_dir_all(root).map_err(at(root))?;
    let mut nth = 1;
    let target = loop {
        let candidate = root.join(numbered(&one.name, nth));
        if holds(&candidate, one) {
            return Ok(candidate);
        }
        if !candidate.exists() {
            break candidate;
        }
        nth += 1;
    };
    placed.created.push(target.clone());
    for (inside, file) in &one.files {
        let to = if one.folder {
            let to = target.join(inside);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(at(parent))?;
            }
            to
        } else {
            target.clone()
        };
        fs::copy(&file.file, &to).map_err(at(to))?;
    }
    Ok(target)
}

fn numbered(name: &str, nth: u32) -> String {
    if nth == 1 {
        return name.to_owned();
    }
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => format!("{stem}-{nth}.{extension}"),
        _ => format!("{name}-{nth}"),
    }
}

/// The path of a picture inside an archive.
pub fn archive_path(place: &str) -> String {
    format!("{DATA}/{place}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_a_picture_of_a_numbered_wallpaper() {
        for place in [
            "wallpapers/1/a.jpg",
            "wallpapers/12/Slides/b c.PNG",
            "wallpapers/2/Фото/в/ї.webp",
        ] {
            assert!(is_place(place), "{place}");
        }
        for place in [
            "wallpapers/1",
            "wallpapers/1/",
            "wallpapers/x/a.jpg",
            "wallpapers//a.jpg",
            "wallpapers/1/../a.jpg",
            "wallpapers/1/./a.jpg",
            "wallpapers/1//a.jpg",
            "wallpapers/1/a.desktop",
            "wallpapers/1/jpg",
            "wallpapers/1/a\n.jpg",
            "icons/1/a.jpg",
            "/wallpapers/1/a.jpg",
        ] {
            assert!(!is_place(place), "{place}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        assert_eq!(numbered("a.jpg", 1), "a.jpg");
        assert_eq!(numbered("a.b.jpg", 2), "a.b-2.jpg");
        assert_eq!(numbered("Slides", 3), "Slides-3");
    }
}
