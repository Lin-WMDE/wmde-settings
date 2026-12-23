// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use cosmic_settings_page::Entity;

#[cfg(feature = "page-accessibility")]
pub mod accessibility;
/// WMDE: applet settings pages, built at runtime from installed schemas.
#[cfg(feature = "wayland")]
pub mod applets;
pub mod applications;
#[cfg(feature = "page-bluetooth")]
pub mod bluetooth;
/// WMDE: built on the applet pages and the panel's applet list, so it goes with them.
#[cfg(feature = "wayland")]
pub mod components;
pub mod desktop;
#[cfg(feature = "page-display")]
pub mod display;
#[cfg(feature = "page-input")]
pub mod input;
#[cfg(feature = "page-networking")]
pub mod networking;
#[cfg(feature = "page-power")]
pub mod power;
/// WMDE: CUPS printers.
#[cfg(feature = "page-printers")]
pub mod printers;
#[cfg(feature = "page-sound")]
pub mod sound;
pub mod system;
pub mod time;

pub type Element<'a> = cosmic::Element<'a, Message>;

#[derive(Clone, Debug)]
pub enum Message {
    // Page-specific messages
    #[cfg(feature = "page-accessibility")]
    Accessibility(accessibility::Message),
    #[cfg(feature = "page-accessibility")]
    AccessibilityMagnifier(accessibility::magnifier::Message),
    #[cfg(feature = "page-accessibility")]
    AccessibilityOsk(accessibility::osk::Message),
    #[cfg(feature = "page-input")]
    AccessibilityShortcuts(input::keyboard::shortcuts::ShortcutMessage),
    // WMDE: key bindings an application handles itself.
    #[cfg(feature = "page-input")]
    AppShortcuts(input::keyboard::shortcuts::app_shortcuts::Message),
    #[cfg(feature = "page-about")]
    About(system::about::Message),
    Appearance(desktop::appearance::Message),
    AppearanceTheme(desktop::appearance::Message),
    AppearancePreview(Option<cosmic::theme::Theme>),
    /// WMDE: the settings in a file, and snapshots of them.
    #[cfg(feature = "page-backup")]
    Backup(system::backup::Message),
    /// WMDE: a runtime applet settings page. Carries the entity of the page it came
    /// from, because these pages are not in `typed_page_ids` and there may be several.
    #[cfg(feature = "wayland")]
    AppletSettings(applets::Message),
    /// WMDE: the Hardware sub-page under System & accounts.
    #[cfg(feature = "page-about")]
    Hardware(system::hardware::Message),
    Applications(applications::Message),
    #[cfg(feature = "page-bluetooth")]
    Bluetooth(bluetooth::Message),
    #[cfg(feature = "page-printers")]
    Printers(printers::Message),
    #[cfg(feature = "page-input")]
    CustomShortcuts(input::keyboard::shortcuts::custom::Message),
    #[cfg(feature = "page-date")]
    DateAndTime(time::date::Message),
    #[cfg(feature = "page-default-apps")]
    DefaultApps(applications::default_apps::Message),
    Desktop(desktop::Message),
    DesktopWallpaper(desktop::wallpaper::Message),
    #[cfg(feature = "page-workspaces")]
    DesktopWorkspaces(desktop::workspaces::Message),
    #[cfg(feature = "page-display")]
    Displays(display::Message),
    External {
        id: String,
        message: Vec<u8>,
    },
    #[cfg(feature = "page-input")]
    Input(input::Message),
    #[cfg(feature = "page-input")]
    DrawingTablet(input::drawing_tablet::Message),
    #[cfg(feature = "page-input")]
    Keyboard(input::keyboard::Message),
    #[cfg(feature = "page-input")]
    KeyboardShortcuts(input::keyboard::shortcuts::Message),
    #[cfg(feature = "page-legacy-applications")]
    LegacyApplications(applications::legacy_applications::Message),
    #[cfg(feature = "page-input")]
    ManageWindowShortcuts(input::keyboard::shortcuts::ShortcutMessage),
    #[cfg(feature = "page-input")]
    MoveWindowShortcuts(input::keyboard::shortcuts::ShortcutMessage),
    #[cfg(feature = "page-input")]
    NavShortcuts(input::keyboard::shortcuts::ShortcutMessage),
    #[cfg(feature = "page-networking")]
    Networking(networking::Message),
    Page(Entity),
    /// WMDE: the panels, and the runtime pages of individual panels. Carries the entity of
    /// the page it came from, because those pages are not in `typed_page_ids` and there may
    /// be any number of them.
    #[cfg(feature = "wayland")]
    Panels(desktop::panel::Message),
    /// WMDE: one panel's applet list, likewise entity-tagged.
    #[cfg(feature = "wayland")]
    PanelApplet {
        page: Entity,
        message: desktop::panel::applets_inner::Message,
    },
    #[cfg(feature = "page-power")]
    Power(power::Message),
    #[cfg(feature = "page-region")]
    Region(time::region::Message),
    #[cfg(feature = "page-sound")]
    Sound(sound::Message),
    #[cfg(feature = "page-sound")]
    SoundApplications(sound::applications::Message),
    #[cfg(feature = "page-sound")]
    SoundDeviceProfiles(sound::device_profiles::Message),
    /// WMDE: listening to the inputs.
    #[cfg(feature = "page-sound")]
    SoundListening(sound::listening::Message),
    StartupApps(applications::startup_apps::Message),
    OptionalComponents(applications::optional_components::Message),
    #[cfg(feature = "page-users")]
    User(system::users::Message),
    #[cfg(feature = "page-input")]
    SystemShortcuts(input::keyboard::shortcuts::ShortcutMessage),
    #[cfg(feature = "page-input")]
    TilingShortcuts(input::keyboard::shortcuts::ShortcutMessage),
    #[cfg(feature = "page-networking")]
    Bridges(networking::bridges::Message),
    // WMDE: network profiles.
    #[cfg(feature = "page-networking")]
    NetworkProfiles(networking::profiles::Message),
    #[cfg(feature = "page-networking")]
    Vpn(networking::vpn::Message),
    #[cfg(feature = "page-networking")]
    WiFi(networking::wifi::Message),
    #[cfg(feature = "page-window-management")]
    WindowManagement(desktop::window_management::Message),
    #[cfg(feature = "page-networking")]
    Wired(networking::wired::Message),
    #[cfg(feature = "page-workspaces")]
    Workspaces(desktop::workspaces::Message),

    // Common page functionality
    CloseContextDrawer,
}

impl From<Message> for crate::Message {
    fn from(message: Message) -> Self {
        crate::Message::PageMessage(message)
    }
}
