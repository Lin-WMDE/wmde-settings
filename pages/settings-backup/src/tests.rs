//! The whole way of an archive: from one machine to another, and back after a failure.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use crate::manifest::{Carried, FileKind, Key, Manifest};
use crate::*;

const NOW: Version = Version::new(1, 12, 10);

/// A machine with one user, in a directory of its own.
struct Pc {
    _root: TempDir,
    dirs: Dirs,
}

impl Pc {
    fn new(user: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home").join(user);
        let dirs = Dirs {
            config: home.join(".config"),
            data: home.join(".local/share"),
            state: home.join(".local/state"),
            runtime: root.path().join("run/1000"),
            system_data: vec![root.path().join("usr/share")],
            home,
        };
        for dir in [&dirs.config, &dirs.data, &dirs.state, &dirs.system_data[0]] {
            fs::create_dir_all(dir).unwrap();
        }
        let pc = Self { _root: root, dirs };
        for applet in ["fun.wmde.AppletTime", "fun.wmde.AppList"] {
            pc.package(
                &format!("applications/{applet}.desktop"),
                "[Desktop Entry]\nX-CosmicApplet=true\n",
            );
        }
        pc.package("icons/WMDE/index.theme", "");
        pc.package("icons/WMDE/cursors/default", "");
        pc
    }

    fn home(&self, path: &str) -> PathBuf {
        self.dirs.home.join(path)
    }

    /// A path in the home directory, as a string of RON.
    fn quoted(&self, path: &str) -> String {
        ron::ser::to_string(self.home(path).to_str().unwrap()).unwrap()
    }

    fn put(path: &Path, content: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn package(&self, path: &str, content: &str) {
        Self::put(&self.dirs.system_data[0].join(path), content);
    }

    /// `id/v1/key`
    fn key(&self, path: &str) -> PathBuf {
        self.dirs.config.join("wmde").join(path)
    }

    fn set(&self, path: &str, text: impl AsRef<[u8]>) {
        Self::put(&self.key(path), text);
    }

    fn get(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.key(path)).ok()
    }

    /// Every setting on the disk, also those archives do not hold.
    fn settings(&self) -> BTreeMap<PathBuf, String> {
        files(&self.dirs.config)
    }

    fn export(&self) -> (PathBuf, Vec<Note>) {
        let file = self.home("settings.zip");
        let exported = export(&self.dirs, NOW, &file).unwrap();
        (file, exported.notes)
    }

    fn open(&self, file: &Path) -> Result<Archive, Error> {
        crate::open(&self.dirs, NOW, file)
    }

    fn import(&self, file: &Path) -> Result<Report, Error> {
        import(&self.dirs, NOW, &self.open(file)?, &machine(), &[])
    }

    fn snapshots(&self) -> Vec<snapshots::Snapshot> {
        snapshots::list(&self.dirs).unwrap()
    }

    /// Nothing an import works with is left behind.
    fn is_tidy(&self) -> bool {
        let snapshots = self.dirs.data.join("wmde/snapshots");
        let own_data = fs::read_dir(self.dirs.data.join("wmde"));
        !snapshots.join(".importing").exists()
            && own_data.is_ok_and(|mut entries| {
                !entries.any(|entry| {
                    entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".settings-import")
                })
            })
    }
}

fn machine() -> Machine {
    Machine {
        monitors: vec!["HDMI-A-1".to_owned()],
        fonts: BTreeSet::from(["noto sans".to_owned()]),
    }
}

fn files(root: &Path) -> BTreeMap<PathBuf, String> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| {
            let name = entry.path().strip_prefix(root).unwrap().to_path_buf();
            let text = String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).into_owned();
            (name, text)
        })
        .collect()
}

/// The names in an archive and what is under them.
fn unzip(file: &Path) -> Vec<(String, Vec<u8>)> {
    let mut zip = ZipArchive::new(File::open(file).unwrap()).unwrap();
    (0..zip.len())
        .map(|index| {
            let mut entry = zip.by_index(index).unwrap();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (entry.name().unwrap().into_owned(), bytes)
        })
        .collect()
}

fn zip(file: &Path, entries: &[(String, Vec<u8>)]) {
    let mut zip = ZipWriter::new(File::create(file).unwrap());
    for (name, bytes) in entries {
        zip.start_file(name.as_str(), SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

/// An archive nobody exported.
struct Forged {
    manifest: Manifest,
    entries: Vec<(String, Vec<u8>)>,
}

impl Forged {
    fn new(keys: &[(&str, &str, &str)]) -> Self {
        let mut forged = Self {
            manifest: Manifest {
                format: 1,
                stack: NOW.to_string(),
                created: "2026-01-02T03:04:05Z".to_owned(),
                kind: Kind::Export,
                keys: Vec::new(),
                left_out: Vec::new(),
                files: Vec::new(),
            },
            entries: Vec::new(),
        };
        for (id, key, text) in keys {
            let key = Key {
                id: (*id).to_owned(),
                version: 1,
                key: (*key).to_owned(),
            };
            forged.entries.push((key.path(), text.as_bytes().to_vec()));
            forged.manifest.keys.push(key);
        }
        forged
    }

    fn picture(mut self, path: &str, source: &str, bytes: &[u8]) -> Self {
        self.manifest.files.push(Carried {
            kind: FileKind::Wallpaper,
            path: path.to_owned(),
            source: source.to_owned(),
        });
        self.entries.push((path.to_owned(), bytes.to_vec()));
        self
    }

    fn entry(mut self, name: &str) -> Self {
        self.entries.push((name.to_owned(), b"1".to_vec()));
        self
    }

    fn manifest(mut self, change: impl FnOnce(&mut Manifest)) -> Self {
        change(&mut self.manifest);
        self
    }

    fn save(&self, pc: &Pc) -> PathBuf {
        let list = ron::ser::to_string(&self.manifest).unwrap();
        let mut entries = vec![("manifest.ron".to_owned(), list.into_bytes())];
        entries.extend(self.entries.iter().cloned());
        let file = pc.home("forged.zip");
        zip(&file, &entries);
        file
    }
}

fn background(path: &str) -> String {
    format!(
        "(output:\"all\",source:Path({path}),filter_by_theme:false,rotation_frequency:300,\
         filter_method:Lanczos,scaling_mode:Zoom,sampling_method:Alphanumeric)"
    )
}

/// A desk somebody lives at.
fn lived_in(user: &str) -> Pc {
    let pc = Pc::new(user);
    pc.set("fun.wmde.Comp/v1/active_hint", "true");
    pc.set("fun.wmde.Theme.Dark/v2/name", "\"WMDE \\\"Dark\\\" є\"");
    pc.set("fun.wmde.Theme.Dark/v2/icon_theme", "\"WMDE\"");
    pc.set("fun.wmde.ThemeBundle.моя-тема.Theme/v2/is_dark", "true");
    pc.set("fun.wmde.Panel.Panel/v1/output", "Name(\"HDMI-A-1\")");
    pc.set(
        "fun.wmde.Panel.Panel/v1/plugins_center",
        "Some([\"fun.wmde.AppletTime\"])",
    );
    Pc::put(&pc.home("Pictures/photo.jpg"), b"a picture");
    pc.set(
        "fun.wmde.Background.Dark/v1/all",
        background(&pc.quoted("Pictures/photo.jpg")),
    );
    pc.set(
        "fun.wmde.files/v1/favorites",
        format!("[Home,Path({})]", pc.quoted("Projects")),
    );
    pc
}

#[test]
fn settings_come_back_as_they_were() {
    let pc = lived_in("anna");
    let before = pc.settings();
    let (file, notes) = pc.export();
    assert_eq!(notes, []);

    fs::remove_dir_all(pc.key("")).unwrap();
    pc.set("fun.wmde.Comp/v1/autotile", "true");
    let report = pc.import(&file).unwrap();
    assert_eq!(report.notes, []);
    // `autotile` was not in the file.
    assert!(report.defaults);
    assert_eq!(pc.settings(), before);
    assert!(pc.is_tidy());

    // Nothing changes the second time, and nothing goes back to a default.
    assert!(!pc.import(&file).unwrap().defaults);
    assert_eq!(pc.settings(), before);
}

#[test]
fn settings_move_to_another_user_of_another_machine() {
    let anna = lived_in("anna");
    let (file, _) = anna.export();
    let petro = Pc::new("petro");
    let report = petro.import(&file).unwrap();
    assert_eq!(report.notes, []);

    let favorites = petro.get("fun.wmde.files/v1/favorites").unwrap();
    assert_eq!(
        favorites,
        format!("[Home,Path({})]", petro.quoted("Projects"))
    );
    // The picture came along.
    let wallpaper = petro.home(".local/share/wmde/wallpapers/photo.jpg");
    assert_eq!(fs::read(&wallpaper).unwrap(), b"a picture");
    assert_eq!(
        petro.get("fun.wmde.Background.Dark/v1/all").unwrap(),
        background(&petro.quoted(".local/share/wmde/wallpapers/photo.jpg"))
    );
    // Nothing about the first user did.
    for (name, bytes) in unzip(&file) {
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("home/anna"), "{name}: {text}");
    }
    assert!(petro.dirs.state.join("wmde").read_dir().unwrap().count() > 0);
}

#[test]
fn a_picture_is_put_once() {
    let anna = lived_in("anna");
    let (file, _) = anna.export();
    let petro = Pc::new("petro");
    let wallpapers = petro.home(".local/share/wmde/wallpapers");
    Pc::put(&wallpapers.join("photo.jpg"), b"another picture");
    petro.import(&file).unwrap();
    petro.import(&file).unwrap();
    assert_eq!(
        files(&wallpapers),
        BTreeMap::from([
            ("photo.jpg".into(), "another picture".to_owned()),
            ("photo-2.jpg".into(), "a picture".to_owned()),
        ])
    );
    assert!(
        petro
            .get("fun.wmde.Background.Dark/v1/all")
            .unwrap()
            .contains("wallpapers/photo-2.jpg")
    );
}

#[test]
fn a_slideshow_brings_its_folder_and_leaves_other_uses_of_it() {
    let anna = Pc::new("anna");
    Pc::put(&anna.home("Slides/a.jpg"), b"a");
    Pc::put(&anna.home("Slides/more/b.PNG"), b"b");
    Pc::put(&anna.home("Slides/notes.txt"), b"private");
    anna.set(
        "fun.wmde.Background.Dark/v1/all",
        background(&anna.quoted("Slides")),
    );
    anna.set(
        "fun.wmde.files/v1/favorites",
        format!("[Path({})]", anna.quoted("Slides")),
    );
    let (file, notes) = anna.export();
    assert_eq!(notes, []);
    assert!(!unzip(&file).iter().any(|(name, _)| name.contains("notes")));

    let petro = Pc::new("petro");
    petro.import(&file).unwrap();
    let slides = petro.home(".local/share/wmde/wallpapers/Slides");
    assert_eq!(
        files(&slides),
        BTreeMap::from([
            ("a.jpg".into(), "a".to_owned()),
            ("more/b.PNG".into(), "b".to_owned()),
        ])
    );
    assert_eq!(
        petro.get("fun.wmde.Background.Dark/v1/all").unwrap(),
        background(&petro.quoted(".local/share/wmde/wallpapers/Slides"))
    );
    // A bookmark of the same folder is a bookmark, not a wallpaper.
    assert_eq!(
        petro.get("fun.wmde.files/v1/favorites").unwrap(),
        format!("[Path({})]", petro.quoted("Slides"))
    );

    // At home everything is where it was.
    let before = anna.settings();
    anna.import(&file).unwrap();
    assert_eq!(anna.settings(), before);
    assert!(!anna.home(".local/share/wmde/wallpapers").exists());
}

#[test]
fn shipped_wallpapers_and_colors_carry_no_picture() {
    let pc = Pc::new("anna");
    pc.package("backgrounds/wmde/default.jpg", "shipped");
    let shipped = pc.dirs.system_data[0].join("backgrounds/wmde/default.jpg");
    pc.set(
        "fun.wmde.Background/v1/all",
        background(&ron::ser::to_string(shipped.to_str().unwrap()).unwrap()),
    );
    let (file, notes) = pc.export();
    assert_eq!(notes, []);
    assert!(
        !unzip(&file)
            .iter()
            .any(|(name, _)| name.starts_with("data/"))
    );
}

#[test]
fn secrets_and_devices_stay_here() {
    let pc = lived_in("anna");
    let secret = "\"hunter2\"";
    for key in [
        "fun.wmde.NetworkProfiles/v1/profiles",
        "fun.wmde.AppletNetwork/v1/openconnect_servercerts",
        "fun.wmde.Audio/v1/listen",
        "fun.wmde.Greeter/v1/users",
        "fun.wmde.Comp/v1/pinned_workspaces",
        "fun.wmde.start-menu/v1/recent_applications",
        "fun.wmde.Viewer/v2/last_dir",
        "com.example.Applet/v1/api_key",
    ] {
        pc.set(key, secret);
    }
    pc.set(
        "fun.wmde.files/v1/favorites",
        "[Network(uri:\"smb://anna:hunter2@nas/share\",name:\"nas\",path:\"/x\")]",
    );
    Pc::put(&pc.dirs.state.join("wmde/fun.wmde.files/v1/state"), secret);
    let before = pc.settings();

    let (file, notes) = pc.export();
    assert_eq!(notes, [Note::PasswordsRemoved(1)]);
    for (name, bytes) in unzip(&file) {
        assert!(
            !String::from_utf8_lossy(&bytes).contains("hunter2"),
            "{name}"
        );
    }
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // And an import does not touch what it does not bring.
    pc.import(&file).unwrap();
    let mut after = pc.settings();
    let favorites = PathBuf::from("wmde/fun.wmde.files/v1/favorites");
    assert!(after[&favorites].contains("smb://anna@nas/share"));
    after.insert(favorites.clone(), before[&favorites].clone());
    assert_eq!(after, before);
}

#[test]
fn an_unreadable_setting_is_told_about() {
    let pc = lived_in("anna");
    pc.set("fun.wmde.Comp/v1/broken", "(((");
    pc.set("fun.wmde.Comp/v1/binary", [0xff, 0xfe]);
    pc.set("fun.wmde.term/v1/profiles", "5");
    pc.set(
        "fun.wmde.Comp/v1/large",
        format!("\"{}\"", "a".repeat(1 << 20)),
    );
    let (file, notes) = pc.export();
    let unreadable = |id: &str, key: &str| Note::UnreadableKey {
        id: id.to_owned(),
        key: key.to_owned(),
    };
    assert_eq!(
        notes,
        [
            unreadable("fun.wmde.Comp", "binary"),
            unreadable("fun.wmde.Comp", "broken"),
            unreadable("fun.wmde.Comp", "large"),
            unreadable("fun.wmde.term", "profiles"),
        ]
    );
    pc.open(&file).unwrap();
}

#[test]
fn an_archive_of_a_newer_version_is_refused() {
    let pc = lived_in("anna");
    let before = pc.settings();
    for change in [
        (|manifest| manifest.stack = "1.12.11".to_owned()) as fn(&mut Manifest),
        |manifest| manifest.stack = "1.13.0".to_owned(),
        |manifest| manifest.format = 2,
    ] {
        let file = Forged::new(&[("fun.wmde.Comp", "a", "1")])
            .manifest(change)
            .save(&pc);
        assert!(matches!(pc.import(&file), Err(Error::Newer(_))));
    }
    // What the newer one writes need not even look like a manifest of this one.
    let file = pc.home("future.zip");
    zip(
        &file,
        &[(
            "manifest.ron".to_owned(),
            b"(format: 7, stack: \"3.0.1\", kind: Cloud(5), keys: {})".to_vec(),
        )],
    );
    assert!(matches!(pc.import(&file), Err(Error::Newer(version)) if version == "3.0.1"));
    assert_eq!(pc.settings(), before);
    assert_eq!(pc.snapshots(), []);
}

#[test]
fn an_archive_of_an_older_version_is_taken() {
    let pc = Pc::new("anna");
    let file = Forged::new(&[("fun.wmde.Comp", "a", "1")])
        .manifest(|manifest| manifest.stack = "1.12.9".to_owned())
        .save(&pc);
    pc.import(&file).unwrap();
    assert_eq!(pc.get("fun.wmde.Comp/v1/a").as_deref(), Some("1"));
}

#[test]
fn an_archive_packed_again_is_taken() {
    let pc = lived_in("anna");
    let before = pc.settings();
    let (file, _) = pc.export();
    let mut entries = unzip(&file);

    entries.reverse();
    let reversed = pc.home("reversed.zip");
    zip(&reversed, &entries);
    pc.import(&reversed).unwrap();
    assert_eq!(pc.settings(), before);

    let inside = pc.home("folder.zip");
    for (name, _) in &mut entries {
        *name = format!("wmde settings/{name}");
    }
    zip(&inside, &entries);
    pc.import(&inside).unwrap();
    assert_eq!(pc.settings(), before);

    // Two of them are not one.
    entries.push(("other/manifest.ron".to_owned(), b"()".to_vec()));
    zip(&inside, &entries);
    assert!(matches!(pc.open(&inside), Err(Error::Damaged(_))));
}

#[test]
fn a_file_of_something_else_is_not_settings() {
    let pc = Pc::new("anna");
    let file = pc.home("other.zip");
    zip(&file, &[("readme.txt".to_owned(), b"hello".to_vec())]);
    assert!(matches!(pc.open(&file), Err(Error::NotSettings)));
    fs::write(&file, "not a zip").unwrap();
    assert!(matches!(pc.open(&file), Err(Error::NotSettings)));
    fs::write(&file, "").unwrap();
    assert!(matches!(pc.open(&file), Err(Error::NotSettings)));
    assert!(matches!(
        pc.open(&pc.home("missing.zip")),
        Err(Error::Io(..))
    ));
}

#[test]
fn a_foreign_archive_is_checked_before_anything_is_written() {
    let pc = lived_in("anna");
    let good = ("fun.wmde.Comp", "a", "1");
    let forged = || Forged::new(&[good]);
    let photo = "data/wallpapers/1/a.jpg";
    let bad: Vec<(&str, Forged)> = vec![
        ("unlisted", forged().entry("config/fun.wmde.Comp/v1/b")),
        ("outside", forged().entry("../../.bashrc")),
        ("absolute", forged().entry("/etc/passwd")),
        ("inside out", forged().entry("config/../../x")),
        ("dot", forged().entry("config/./x")),
        ("backslash", forged().entry("config\\x")),
        ("foreign id", Forged::new(&[("com.example.App", "a", "1")])),
        ("no id", Forged::new(&[("fun.wmde.", "a", "1")])),
        ("id outside", Forged::new(&[("fun.wmde.a/../b", "a", "1")])),
        (
            "key outside",
            Forged::new(&[("fun.wmde.Comp", "../a", "1")]),
        ),
        ("hidden key", Forged::new(&[("fun.wmde.Comp", ".a", "1")])),
        ("no key", Forged::new(&[("fun.wmde.Comp", "", "1")])),
        (
            "not RON",
            Forged::new(&[good, ("fun.wmde.Comp", "b", "(((")]),
        ),
        ("empty", Forged::new(&[good, ("fun.wmde.Comp", "b", "")])),
        (
            "too deep",
            Forged::new(&[("fun.wmde.Comp", "b", &"[".repeat(5000))]),
        ),
        (
            "too large",
            Forged::new(&[(
                "fun.wmde.Comp",
                "b",
                &format!("\"{}\"", "a".repeat(1 << 20)),
            )]),
        ),
        (
            "unknown token",
            Forged::new(&[("fun.wmde.Comp", "b", "\"{wmde:etc}/passwd\"")]),
        ),
        (
            "a picture that is not there",
            Forged::new(&[(
                "fun.wmde.Background",
                "all",
                &background("\"{wmde:files}/wallpapers/1/a.jpg\""),
            )]),
        ),
        (
            "a picture where none belongs",
            Forged::new(&[(
                "fun.wmde.term",
                "font",
                "\"{wmde:files}/wallpapers/1/a.jpg\"",
            )])
            .picture(photo, "/a.jpg", b"1"),
        ),
        (
            "not a picture",
            forged().picture("data/wallpapers/1/a.desktop", "/a", b"1"),
        ),
        (
            "not a wallpaper",
            forged().picture("data/icons/1/a.png", "/a", b"1"),
        ),
        (
            "a picture outside",
            forged().picture("data/wallpapers/1/../../a.png", "/a", b"1"),
        ),
        (
            "an unknown token of a picture",
            forged().picture(photo, "{wmde:root}/a.jpg", b"1"),
        ),
        (
            "missing",
            forged().manifest(|manifest| {
                manifest.keys.push(Key {
                    id: "fun.wmde.Comp".to_owned(),
                    version: 1,
                    key: "b".to_owned(),
                });
            }),
        ),
        (
            "listed twice",
            forged().manifest(|manifest| {
                manifest.keys.push(manifest.keys[0].clone());
            }),
        ),
        (
            "version of a config",
            forged().manifest(|manifest| manifest.keys[0].version = 0),
        ),
        (
            "version of the stack",
            forged().manifest(|manifest| manifest.stack = "1.12".to_owned()),
        ),
        ("format", forged().manifest(|manifest| manifest.format = 0)),
        (
            "commands nobody can read",
            Forged::new(&[("fun.wmde.term", "profiles", "[1]")]),
        ),
    ];
    let before = files(&pc.dirs.home);
    for (what, forged) in &bad {
        let file = forged.save(&pc);
        let result = pc.import(&file);
        assert!(
            matches!(result, Err(Error::Damaged(_))),
            "{what}: {result:?}"
        );
        fs::remove_file(file).unwrap();
        assert_eq!(files(&pc.dirs.home), before, "{what}");
    }
}

#[test]
fn a_link_in_an_archive_is_refused() {
    let pc = Pc::new("anna");
    let file = pc.home("link.zip");
    let mut zip = ZipWriter::new(File::create(&file).unwrap());
    let options = SimpleFileOptions::default();
    zip.start_file("manifest.ron", options).unwrap();
    zip.write_all(b"()").unwrap();
    zip.add_symlink("config", "/etc", options).unwrap();
    zip.finish().unwrap();
    assert!(matches!(pc.open(&file), Err(Error::Damaged(why)) if why.contains("link")));
}

#[test]
fn a_changed_byte_is_noticed() {
    let pc = Pc::new("anna");
    pc.set("fun.wmde.Comp/v1/a", "\"needle-in-the-archive\"");
    let (file, _) = pc.export();
    let mut entries = unzip(&file);
    entries.retain(|(name, _)| name != "nothing");
    let stored = pc.home("stored.zip");
    let mut zip = ZipWriter::new(File::create(&stored).unwrap());
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in &entries {
        zip.start_file(name.as_str(), options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
    pc.open(&stored).unwrap();

    let mut bytes = fs::read(&stored).unwrap();
    let at = bytes
        .windows(6)
        .position(|window| window == b"needle")
        .unwrap();
    bytes[at] = b'N';
    fs::write(&stored, bytes).unwrap();
    assert!(matches!(pc.open(&stored), Err(Error::Damaged(_))));
}

#[test]
fn an_excluded_key_is_passed_over() {
    let pc = Pc::new("anna");
    pc.set("fun.wmde.NetworkProfiles/v1/profiles", "\"mine\"");
    let file = Forged::new(&[
        ("fun.wmde.Comp", "a", "1"),
        ("fun.wmde.NetworkProfiles", "profiles", "\"theirs\""),
        ("fun.wmde.AppletNetwork", "openconnect_servercerts", "{}"),
    ])
    .save(&pc);
    let report = pc.import(&file).unwrap();
    let excluded = |id: &str, key: &str| Note::ExcludedKey {
        id: id.to_owned(),
        key: key.to_owned(),
    };
    assert_eq!(
        report.notes,
        [
            excluded("fun.wmde.NetworkProfiles", "profiles"),
            excluded("fun.wmde.AppletNetwork", "openconnect_servercerts"),
        ]
    );
    assert_eq!(pc.get("fun.wmde.Comp/v1/a").as_deref(), Some("1"));
    assert_eq!(
        pc.get("fun.wmde.NetworkProfiles/v1/profiles").as_deref(),
        Some("\"mine\"")
    );
    assert_eq!(
        pc.get("fun.wmde.AppletNetwork/v1/openconnect_servercerts"),
        None
    );
}

#[test]
fn what_is_not_on_this_machine_is_left_out() {
    let pc = Pc::new("anna");
    let theme = "fun.wmde.Theme.Dark";
    let panel = "fun.wmde.Panel.Panel";
    let font =
        |family: &str| format!("(family:\"{family}\",weight:Normal,stretch:Normal,style:Normal)");
    let file = Forged::new(&[
        (panel, "output", "Name(\"DP-3\")"),
        ("fun.wmde.Panel.Panel2", "output", "Name(\"HDMI-A-1\")"),
        ("fun.wmde.Panel.Panel3", "output", "Active"),
        (
            panel,
            "plugins_wings",
            "Some(([\"fun.wmde.AppList\",\"com.example.Gone\"],[\"com.example.Gone\"]))",
        ),
        (panel, "plugins_center", "Some([\"fun.wmde.AppletTime\"])"),
        (panel, "size", "XS"),
        (theme, "icon_theme", "\"Nowhere\""),
        (theme, "cursor_theme", "Some(\"WMDE\")"),
        (theme, "font", &font("Noto Sans")),
        (theme, "mono_font", &font("Nowhere Mono")),
        ("fun.wmde.Comp", "cursor_theme", "Some(\"../../etc\")"),
        (
            "fun.wmde.Background.Dark",
            "all",
            &background("\"/usr/share/nowhere.jpg\""),
        ),
    ])
    .save(&pc);
    let report = pc.import(&file).unwrap();
    assert_eq!(
        report.notes,
        [
            Note::MissingApplet("com.example.Gone".to_owned()),
            Note::MissingIconTheme("Nowhere".to_owned()),
            Note::MissingCursorTheme("../../etc".to_owned()),
            Note::MissingFont("Nowhere Mono".to_owned()),
            Note::MissingMonitor("DP-3".to_owned()),
            Note::MissingWallpaper("/usr/share/nowhere.jpg".into()),
        ]
    );
    let got = |key: &str| pc.get(key);
    assert_eq!(got("fun.wmde.Panel.Panel/v1/output").unwrap(), "All");
    assert_eq!(
        got("fun.wmde.Panel.Panel2/v1/output").unwrap(),
        "Name(\"HDMI-A-1\")"
    );
    assert_eq!(got("fun.wmde.Panel.Panel3/v1/output").unwrap(), "Active");
    assert_eq!(
        got("fun.wmde.Panel.Panel/v1/plugins_wings").unwrap(),
        "Some(([\"fun.wmde.AppList\"],[]))"
    );
    assert_eq!(got("fun.wmde.Theme.Dark/v1/icon_theme"), None);
    assert_eq!(got("fun.wmde.Theme.Dark/v1/mono_font"), None);
    assert!(got("fun.wmde.Theme.Dark/v1/font").is_some());
    assert!(got("fun.wmde.Theme.Dark/v1/cursor_theme").is_some());
    assert_eq!(got("fun.wmde.Background.Dark/v1/all"), None);
}

fn with_commands() -> Forged {
    Forged::new(&[
        (
            "fun.wmde.Settings.Shortcuts",
            "custom",
            "{(modifiers:[Super],key:\"b\"):Spawn(\"{wmde:home}/bin/run\"),\
             (modifiers:[Super],key:\"c\"):Close}",
        ),
        (
            "fun.wmde.Settings.Shortcuts",
            "system_actions",
            "{LockScreen:\"evil\",Terminal:\"foot\",ActionOfYesterday:\"x\"}",
        ),
        (
            "fun.wmde.files",
            "context_actions",
            "[(name:\"Pack\",confirm:true,selection:Any,steps:[\"one %F\",\"two %F\"]),\
             (name:\"Known\",confirm:false,selection:Any,steps:[\"known %F\"])]",
        ),
        (
            "fun.wmde.term",
            "profiles",
            "{0:(name:\"Server\",command:\"ssh nas\",tab_title:\"nas\"),\
             1:(name:\"Plain\",command:\"\",tab_title:\"kept\")}",
        ),
        (
            "fun.wmde.Comp",
            "xwayland_eavesdropping",
            "(keyboard:All,pointer:false)",
        ),
        ("fun.wmde.Comp", "a", "1"),
    ])
}

fn pc_with_known_commands() -> Pc {
    let pc = Pc::new("anna");
    pc.package(
        "wmde/fun.wmde.Settings.Shortcuts/v1/system_actions",
        "{Terminal:\"foot\",LockScreen:\"loginctl lock-session\"}",
    );
    pc.set(
        "fun.wmde.files/v1/context_actions",
        "[(name:\"Known\",steps:[\"known %F\"])]",
    );
    pc
}

#[test]
fn commands_are_shown_unless_they_are_here_already() {
    use cosmic_settings_config::shortcuts::action::System;

    let pc = pc_with_known_commands();
    let archive = pc.open(&with_commands().save(&pc)).unwrap();
    let command = |trigger: Trigger, text: &str| Command {
        trigger,
        text: text.to_owned(),
    };
    let new = archive.new_commands(&pc.dirs).unwrap();
    assert_eq!(
        new[1..],
        [
            command(Trigger::System(System::LockScreen), "evil"),
            command(Trigger::FileAction("Pack".into()), "one %F"),
            command(Trigger::FileAction("Pack".into()), "two %F"),
            command(Trigger::Terminal("Server".to_owned()), "ssh nas"),
            command(Trigger::KeyCapture, "keyboard: All"),
        ]
    );
    assert!(matches!(new[0].trigger, Trigger::Shortcut(_)));
    // As it will run here, not as the file spells it.
    assert_eq!(new[0].text, pc.home("bin/run").to_str().unwrap());
}

#[test]
fn a_known_command_on_something_else_is_new() {
    let pc = pc_with_known_commands();
    let file = Forged::new(&[(
        "fun.wmde.Settings.Shortcuts",
        "system_actions",
        "{LockScreen:\"foot\"}",
    )])
    .save(&pc);
    let new = pc.open(&file).unwrap().new_commands(&pc.dirs).unwrap();
    assert_eq!(new.len(), 1);
}

#[test]
fn refused_commands_do_not_come_in() {
    let pc = pc_with_known_commands();
    let archive = pc.open(&with_commands().save(&pc)).unwrap();
    let refused = archive.new_commands(&pc.dirs).unwrap();
    import(&pc.dirs, NOW, &archive, &machine(), &refused).unwrap();

    let after = pc.open(&pc.export().0).unwrap();
    assert_eq!(
        after.new_commands(&pc_with_known_commands().dirs).unwrap(),
        []
    );
    let custom = pc.get("fun.wmde.Settings.Shortcuts/v1/custom").unwrap();
    assert!(custom.contains("Close") && !custom.contains("Spawn"));
    let system = pc
        .get("fun.wmde.Settings.Shortcuts/v1/system_actions")
        .unwrap();
    assert!(system.contains("foot") && system.contains("ActionOfYesterday"));
    assert!(!system.contains("evil"));
    let actions = pc.get("fun.wmde.files/v1/context_actions").unwrap();
    assert!(actions.contains("Known") && actions.contains("confirm:false"));
    assert!(!actions.contains("Pack"));
    let profiles = pc.get("fun.wmde.term/v1/profiles").unwrap();
    assert!(profiles.contains("tab_title:\"kept\"") && !profiles.contains("Server"));
    // The terminal knows them by a bare number.
    assert!(
        profiles.contains("1:") || profiles.contains("1 :"),
        "{profiles}"
    );
    assert_eq!(pc.get("fun.wmde.Comp/v1/xwayland_eavesdropping"), None);
    assert_eq!(pc.get("fun.wmde.Comp/v1/a").as_deref(), Some("1"));
}

#[test]
fn allowed_commands_come_in_as_they_are() {
    let pc = pc_with_known_commands();
    pc.import(&with_commands().save(&pc)).unwrap();
    let system = pc.get("fun.wmde.Settings.Shortcuts/v1/system_actions");
    assert!(system.unwrap().contains("evil"));
}

#[test]
fn a_failure_in_the_middle_brings_everything_back() {
    let anna = lived_in("anna");
    let (file, _) = anna.export();
    let petro = Pc::new("petro");
    petro.set("fun.wmde.Comp/v1/active_hint", "false");
    petro.set("fun.wmde.Comp/v1/autotile", "true");
    petro.set(
        "fun.wmde.files/v1/favorites",
        "[Network(uri:\"smb://petro:hunter2@nas/\",name:\"nas\",path:\"/x\")]",
    );
    // A directory where the last of the keys goes: by then others are written.
    fs::create_dir_all(petro.key("fun.wmde.files/v1/favorites.d")).unwrap();
    let mut entries = unzip(&file);
    for (name, bytes) in &mut entries {
        if name == "manifest.ron" {
            let mut manifest: Manifest = ron::de::from_bytes(bytes).unwrap();
            manifest.keys.push(Key {
                id: "fun.wmde.files".to_owned(),
                version: 1,
                key: "favorites.d".to_owned(),
            });
            *bytes = ron::ser::to_string(&manifest).unwrap().into_bytes();
        }
    }
    entries.push((
        "config/fun.wmde.files/v1/favorites.d".to_owned(),
        b"1".to_vec(),
    ));
    let file = petro.home("broken.zip");
    zip(&file, &entries);

    let before = petro.settings();
    let result = petro.import(&file);
    assert!(matches!(result, Err(Error::Undone(_))), "{result:?}");
    assert_eq!(petro.settings(), before);
    assert!(petro.is_tidy());
    // The picture went back too, and the snapshot is there to look at.
    let wallpapers = petro.home(".local/share/wmde/wallpapers");
    assert!(files(&wallpapers).is_empty());
    assert_eq!(petro.snapshots().len(), 1);
}

#[test]
fn an_import_that_was_cut_short_is_undone_at_the_next_start() {
    let pc = lived_in("anna");
    let before = pc.settings();
    assert!(recover(&pc.dirs, NOW).is_none());

    let (snapshot, _) = snapshots::make(&pc.dirs, NOW, Kind::BeforeImport).unwrap();
    let marker = pc.dirs.data.join("wmde/snapshots/.importing");
    fs::write(&marker, snapshot.file_name().unwrap().as_encoded_bytes()).unwrap();
    pc.set("fun.wmde.Comp/v1/active_hint", "false");
    pc.set("fun.wmde.Comp/v1/autotile", "true");
    fs::remove_file(pc.key("fun.wmde.files/v1/favorites")).unwrap();
    let cut_short = pc.settings();

    // Not while the import runs.
    let lock = apply::lock(&pc.dirs).unwrap();
    assert!(recover(&pc.dirs, NOW).is_none());
    assert!(matches!(snapshots::create(&pc.dirs, NOW), Err(Error::Busy)));
    drop(lock);

    recover(&pc.dirs, NOW).unwrap().unwrap();
    assert_eq!(pc.settings(), before);
    assert!(recover(&pc.dirs, NOW).is_none());
    // Somebody may have worked with what was left, so that is not lost either.
    snapshots::restore(&pc.dirs, NOW, &pc.snapshots()[0].path).unwrap();
    assert_eq!(pc.settings(), cut_short);
    snapshots::restore(&pc.dirs, NOW, &snapshot).unwrap();

    // A mark that leads nowhere is an error once, not at every start.
    for name in ["gone.zip", "../../x", ""] {
        fs::write(&marker, name).unwrap();
        assert!(recover(&pc.dirs, NOW).unwrap().is_err());
        assert!(recover(&pc.dirs, NOW).is_none());
    }
    assert_eq!(pc.settings(), before);
}

#[test]
fn what_came_of_a_cut_short_import_is_kept_until_the_user_is_told() {
    let pc = lived_in("anna");
    assert_eq!(news(&pc.dirs), None);
    // Nothing to tell is not an error either.
    told(&pc.dirs);

    let (snapshot, _) = snapshots::make(&pc.dirs, NOW, Kind::BeforeImport).unwrap();
    let marker = pc.dirs.data.join("wmde/snapshots/.importing");
    let mark = |name: &[u8]| fs::write(&marker, name).unwrap();

    mark(b"gone.zip");
    assert!(recover(&pc.dirs, NOW).unwrap().is_err());
    assert_eq!(news(&pc.dirs), Some(false));

    // The last word counts, and later starts with nothing to undo do not take it away.
    mark(snapshot.file_name().unwrap().as_encoded_bytes());
    recover(&pc.dirs, NOW).unwrap().unwrap();
    for _ in 0..2 {
        assert!(recover(&pc.dirs, NOW).is_none());
        assert_eq!(news(&pc.dirs), Some(true));
    }
    // It is not taken for a snapshot.
    assert!(
        pc.snapshots()
            .iter()
            .all(|snapshot| snapshot.path.extension().unwrap() == "zip")
    );

    told(&pc.dirs);
    assert_eq!(news(&pc.dirs), None);
}

#[test]
fn going_back_is_tried_again_but_not_forever() {
    let pc = Pc::new("anna");
    pc.set("fun.wmde.Comp/v1/a", "1");
    pc.set("fun.wmde.Comp/v1/z", "1");
    let (snapshot, _) = snapshots::make(&pc.dirs, NOW, Kind::BeforeImport).unwrap();
    let marker = pc.dirs.data.join("wmde/snapshots/.importing");
    let mark = || fs::write(&marker, snapshot.file_name().unwrap().as_encoded_bytes()).unwrap();

    // Something in the way of the last key, which then goes away.
    let blocked = pc.key("fun.wmde.Comp/v1/z");
    let block = || {
        fs::remove_file(&blocked).unwrap();
        fs::create_dir_all(blocked.join("x")).unwrap();
    };
    mark();
    block();
    assert!(recover(&pc.dirs, NOW).unwrap().is_err());
    fs::remove_dir_all(&blocked).unwrap();
    recover(&pc.dirs, NOW).unwrap().unwrap();
    assert_eq!(pc.get("fun.wmde.Comp/v1/z").as_deref(), Some("1"));
    assert!(!marker.exists());

    mark();
    block();
    for _ in 0..3 {
        assert!(recover(&pc.dirs, NOW).unwrap().is_err());
    }
    assert!(recover(&pc.dirs, NOW).is_none());
    assert!(snapshot.exists());
}

#[test]
fn what_no_snapshot_can_hold_is_not_replaced() {
    let pc = Pc::new("anna");
    // `ron` reads this for a component, and not as a part of another text.
    let extended = "#![enable(implicit_some)]\n\"mine\"";
    pc.set("fun.wmde.Tk/v1/extended", extended);
    pc.set("fun.wmde.Tk/v1/both", extended);
    pc.set("fun.wmde.Tk/v1/plain", "1");
    let untouched = |key: &str| Note::UntouchedKey {
        id: "fun.wmde.Tk".to_owned(),
        key: key.to_owned(),
    };
    let unreadable = |key: &str| Note::UnreadableKey {
        id: "fun.wmde.Tk".to_owned(),
        key: key.to_owned(),
    };
    let before = pc.settings();
    assert_eq!(
        snapshots::create(&pc.dirs, NOW).unwrap(),
        [unreadable("both"), unreadable("extended")]
    );

    let file = Forged::new(&[("fun.wmde.Tk", "both", "\"theirs\"")]).save(&pc);
    let report = pc.import(&file).unwrap();
    assert_eq!(report.notes, [untouched("both"), untouched("extended")]);
    assert_eq!(pc.get("fun.wmde.Tk/v1/both").as_deref(), Some(extended));
    assert_eq!(pc.get("fun.wmde.Tk/v1/extended").as_deref(), Some(extended));
    assert_eq!(pc.get("fun.wmde.Tk/v1/plain"), None);

    let snapshot = &pc.snapshots()[0];
    snapshots::restore(&pc.dirs, NOW, &snapshot.path).unwrap();
    assert_eq!(pc.settings(), before);
}

#[test]
fn the_profiles_of_the_terminal_come_back() {
    let pc = Pc::new("anna");
    // As the terminal writes them.
    let profiles =
        "{\n    0: (\n        name: \"Server\",\n        command: \"ssh nas\",\n    ),\n}";
    pc.set("fun.wmde.term/v1/profiles", profiles);
    let (file, notes) = pc.export();
    assert_eq!(notes, []);
    fs::remove_file(pc.key("fun.wmde.term/v1/profiles")).unwrap();
    pc.import(&file).unwrap();
    assert_eq!(
        pc.get("fun.wmde.term/v1/profiles").as_deref(),
        Some(profiles)
    );
}

#[test]
fn nobody_has_to_read_a_million_commands() {
    let pc = Pc::new("anna");
    let steps = |count: usize| format!("[(name:\"x\",steps:[{}])]", "\"x\",".repeat(count));
    let actions =
        |text: &str| Forged::new(&[("fun.wmde.files", "context_actions", text)]).save(&pc);
    assert!(pc.open(&actions(&steps(1_000))).is_ok());
    for text in [
        steps(1_001),
        // Each step comes with the name of its action.
        format!(
            "[(name:\"{}\",steps:[\"x\",\"x\",\"x\"])]",
            "x".repeat(100_000)
        ),
    ] {
        let result = pc.open(&actions(&text));
        assert!(matches!(result, Err(Error::TooMuch(_))), "{result:?}");
    }

    // The user's own do not leave, and still have their snapshots.
    pc.set("fun.wmde.files/v1/context_actions", steps(1_001));
    let result = export(&pc.dirs, NOW, &pc.home("settings.zip"));
    assert!(matches!(result, Err(Error::TooMuch(_))));
    snapshots::create(&pc.dirs, NOW).unwrap();
    let before = pc.settings();
    pc.set("fun.wmde.files/v1/context_actions", "[]");
    snapshots::restore(&pc.dirs, NOW, &pc.snapshots()[0].path).unwrap();
    assert_eq!(pc.settings(), before);
}

#[test]
fn a_name_archives_cannot_have_keeps_the_picture_here() {
    let pc = lived_in("anna");
    let picture = pc.home("Pictures/a\\b.jpg");
    Pc::put(&picture, b"b");
    pc.set(
        "fun.wmde.Background.Light/v1/all",
        background(&pc.quoted("Pictures/a\\b.jpg")),
    );
    let before = pc.settings();
    let (file, notes) = pc.export();
    assert_eq!(notes, [Note::PictureNotCarried(picture)]);
    pc.import(&file).unwrap();
    assert_eq!(pc.settings(), before);
    assert_eq!(pc.snapshots().len(), 1);
}

#[test]
fn a_panel_gets_applets_and_not_any_program() {
    let pc = Pc::new("anna");
    pc.package(
        "applications/org.example.Tool.desktop",
        "[Desktop Entry]\nExec=tool\n",
    );
    let file = Forged::new(&[(
        "fun.wmde.Panel.Panel",
        "plugins_center",
        "Some([\"org.example.Tool\",\"fun.wmde.AppList\"])",
    )])
    .save(&pc);
    let report = pc.import(&file).unwrap();
    assert_eq!(
        report.notes,
        [Note::MissingApplet("org.example.Tool".to_owned())]
    );
    assert_eq!(
        pc.get("fun.wmde.Panel.Panel/v1/plugins_center").as_deref(),
        Some("Some([\"fun.wmde.AppList\"])")
    );
}

#[test]
fn a_snapshot_goes_back_exactly() {
    let pc = lived_in("anna");
    pc.set(
        "fun.wmde.files/v1/favorites",
        "[Network(uri:\"smb://anna:hunter2@nas/\",name:\"nas\",path:\"/x\")]",
    );
    // Gone since, and it still goes back: it was like that.
    pc.set("fun.wmde.Panel.Panel/v1/output", "Name(\"DP-9\")");
    pc.set("fun.wmde.Theme.Dark/v2/icon_theme", "\"Removed\"");
    let before = pc.settings();
    snapshots::create(&pc.dirs, NOW).unwrap();

    let list = pc.snapshots();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].kind, Kind::Snapshot);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&list[0].path), 0o600);
    assert_eq!(mode(list[0].path.parent().unwrap()), 0o700);

    pc.set("fun.wmde.Comp/v1/active_hint", "false");
    pc.set("fun.wmde.Tk/v1/header_size", "Compact");
    let changed = pc.settings();
    let report = snapshots::restore(&pc.dirs, NOW, &list[0].path).unwrap();
    assert_eq!(report.notes, []);
    assert_eq!(pc.settings(), before);

    // Going back is itself something to go back from.
    let list = pc.snapshots();
    assert_eq!(list[0].kind, Kind::BeforeImport);
    snapshots::restore(&pc.dirs, NOW, &list[0].path).unwrap();
    assert_eq!(pc.settings(), changed);

    for snapshot in pc.snapshots() {
        snapshots::remove(&snapshot).unwrap();
    }
    assert_eq!(pc.snapshots(), []);
}

#[test]
fn a_removed_picture_comes_back_with_the_snapshot() {
    let pc = lived_in("anna");
    snapshots::create(&pc.dirs, NOW).unwrap();
    fs::remove_file(pc.home("Pictures/photo.jpg")).unwrap();
    snapshots::restore(&pc.dirs, NOW, &pc.snapshots()[0].path).unwrap();
    assert_eq!(
        fs::read(pc.home(".local/share/wmde/wallpapers/photo.jpg")).unwrap(),
        b"a picture"
    );
}

#[test]
fn old_snapshots_of_imports_go_and_those_of_the_user_stay() {
    let pc = lived_in("anna");
    snapshots::create(&pc.dirs, NOW).unwrap();
    let (file, _) = pc.export();
    for _ in 0..7 {
        pc.import(&file).unwrap();
    }
    let kinds = |kind: Kind| {
        pc.snapshots()
            .iter()
            .filter(|snapshot| snapshot.kind == kind)
            .count()
    };
    assert_eq!(kinds(Kind::BeforeImport), 5);
    assert_eq!(kinds(Kind::Snapshot), 1);

    // The oldest of them is not dropped for having been gone back to.
    let oldest = pc
        .snapshots()
        .into_iter()
        .rfind(|snapshot| snapshot.kind == Kind::BeforeImport)
        .unwrap();
    snapshots::restore(&pc.dirs, NOW, &oldest.path).unwrap();
    assert!(oldest.path.exists());
}

#[test]
fn with_the_clock_set_back_the_new_snapshot_stays() {
    let pc = lived_in("anna");
    let (file, _) = pc.export();
    for nth in 1..=5 {
        let later = Forged::new(&[]).manifest(|manifest| {
            manifest.kind = Kind::BeforeImport;
            manifest.created = format!("2999-01-0{nth}T00:00:00.000Z");
        });
        let snapshots = pc.dirs.data.join("wmde/snapshots");
        fs::create_dir_all(&snapshots).unwrap();
        fs::rename(later.save(&pc), snapshots.join(format!("{nth}.zip"))).unwrap();
    }
    let before = pc.settings();
    pc.set("fun.wmde.Comp/v1/autotile", "true");
    pc.import(&file).unwrap();
    let list = pc.snapshots();
    let made = list
        .iter()
        .find(|one| !one.created.starts_with("2999"))
        .unwrap();
    snapshots::restore(&pc.dirs, NOW, &made.path).unwrap();
    assert_ne!(pc.settings(), before);
}

#[test]
fn a_new_version_of_a_config_gives_way_to_what_the_file_has() {
    let pc = Pc::new("anna");
    pc.set("fun.wmde.Viewer/v2/zoom", "2");
    let file = Forged::new(&[("fun.wmde.Viewer", "zoom", "1")]).save(&pc);
    pc.import(&file).unwrap();
    // `cosmic-config` reads the first version where the second has no key.
    assert_eq!(pc.get("fun.wmde.Viewer/v2/zoom"), None);
    assert_eq!(pc.get("fun.wmde.Viewer/v1/zoom").as_deref(), Some("1"));
}
