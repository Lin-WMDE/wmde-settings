// WMDE: one desktop background whatever the theme mode (user decision 2026-11-25). Every write
// that goes through the store - a theme chosen, the wallpaper page - leaves both modes' live
// background configs pointing at the same picture.

use std::path::PathBuf;

use cosmic_bg_config::{Context, DEFAULT_BACKGROUND, Entry, Source};
use cosmic_config::{Config, ConfigGet, ConfigSet, CosmicConfigEntry};
use cosmic_theme::ThemeBuilder;
use cosmic_theme_bundle_config::{Mode, Part, Store, bundle_id};

fn source(store: &Store, mode: Mode) -> Option<PathBuf> {
    let live = store.live_config(Part::Background, mode).unwrap();
    match live.get::<Entry>(DEFAULT_BACKGROUND).ok()?.source {
        Source::Path(path) => Some(path),
        Source::Color(_) => None,
    }
}

/// Write one mode's live background only, as something outside the store would.
fn set_live(store: &Store, mode: Mode, path: &str) {
    let live = Context(store.live_config(Part::Background, mode).unwrap());
    live.0
        .set(
            DEFAULT_BACKGROUND,
            Entry::new("all".into(), Source::Path(path.into())),
        )
        .unwrap();
    live.set_same_on_all(true).unwrap();
}

#[test]
fn both_modes_show_the_one_background() {
    let root = std::env::temp_dir().join(format!("one-background-{}", std::process::id()));
    // SAFETY: the only test in this binary, so no other thread reads the environment.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("XDG_DATA_DIRS", root.join("system"));
    }
    let store = Store::new().unwrap();

    // The wallpaper page writes the mode it edits; the store copies it to the other mode.
    let dark = Context(store.live_config(Part::Background, Mode::Dark).unwrap());
    dark.0
        .set(
            DEFAULT_BACKGROUND,
            Entry::new("all".into(), Source::Path("/pictures/sea.jpg".into())),
        )
        .unwrap();
    dark.set_same_on_all(true).unwrap();
    assert!(store.mirror_background(Mode::Dark).unwrap());
    assert_eq!(
        source(&store, Mode::Light),
        Some(PathBuf::from("/pictures/sea.jpg"))
    );

    // A theme chosen for one mode sets its picture for both.
    let bundle = Config::new(
        &bundle_id("forest", Part::Background),
        Part::Background.version(),
    )
    .unwrap();
    bundle
        .set(
            DEFAULT_BACKGROUND,
            Entry::new("all".into(), Source::Path("/pictures/forest.jpg".into())),
        )
        .unwrap();
    bundle.set(cosmic_bg_config::SAME_ON_ALL, true).unwrap();
    assert!(store.apply_background("forest", Mode::Light).unwrap());
    for mode in Mode::ALL {
        assert_eq!(
            source(&store, mode),
            Some(PathBuf::from("/pictures/forest.jpg")),
            "{mode:?}"
        );
    }

    // The active theme of the other mode keeps the one background too, so its card shows the
    // picture on the desktop.
    for (mode, builder) in [
        (Mode::Dark, ThemeBuilder::dark()),
        (Mode::Light, ThemeBuilder::light()),
    ] {
        builder
            .write_entry(&store.live_config(Part::Builder, mode).unwrap())
            .unwrap();
        builder
            .build()
            .write_entry(&store.live_config(Part::Theme, mode).unwrap())
            .unwrap();
    }
    let sea = store.save_live_as(Mode::Dark, "Sea").unwrap();
    set_live(&store, Mode::Light, "/pictures/snow.jpg");
    store.save_live_as(Mode::Light, "Snow").unwrap();
    assert_eq!(
        source(&store, Mode::Dark),
        Some(PathBuf::from("/pictures/snow.jpg"))
    );
    let card = Context(store.bundle_config(&sea.slug, Part::Background).unwrap());
    assert_eq!(
        card.0.get::<Entry>(DEFAULT_BACKGROUND).unwrap().source,
        Source::Path("/pictures/snow.jpg".into())
    );

    // A theme reset to its defaults gives its background back to both modes.
    set_live(&store, Mode::Dark, "/pictures/stray.jpg");
    assert!(store.reset_live(Mode::Light).unwrap());
    assert_eq!(source(&store, Mode::Dark), source(&store, Mode::Light));
    assert_ne!(
        source(&store, Mode::Dark),
        Some(PathBuf::from("/pictures/stray.jpg"))
    );

    let _ = std::fs::remove_dir_all(&root);
}
