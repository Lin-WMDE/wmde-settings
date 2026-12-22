// SPDX-License-Identifier: GPL-3.0-only

//! The keys of a shortcut: which one was pressed, and what to call it.
//!
//! The config and the text of an input field keep the names of xkb, which is what the
//! compositor and [`Binding::from_str_partial`] read. Words are for display only.

use cosmic::iced::keyboard::key::Physical;
use cosmic::iced::keyboard::{Key, Location};
use cosmic::iced::platform_specific::shell::wayland::keymap;
use cosmic_settings_config::Binding;
use iced_winit::conversion;
use iced_winit::winit::keyboard::PhysicalKey;
use iced_winit::winit::platform::scancode::PhysicalKeyExtScancode;
use xkbcommon::xkb;
use xkeysym::Keysym;

/// The scan code of a pressed key.
///
/// [`conversion::physical_to_scancode`] gives none for the keys that open the calculator, mail
/// or a browser page, and their presses were dropped; winit's own table has them all.
pub fn scancode(physical: Physical) -> Option<u32> {
    match physical {
        Physical::Code(code) => PhysicalKey::Code(conversion::winit_key_code(code)?).to_scancode(),
        Physical::Unidentified(_) => conversion::physical_to_scancode(physical),
    }
}

/// The keysym the compositor sees for a pressed key.
///
/// A media key goes by its scan code: iced has no name for many of them, and gives one name to
/// several others, such as sleep and suspend.
pub fn keysym(scancode: u32, key: Key, location: Location) -> Option<Keysym> {
    let by_scancode = keysym_of_scancode(scancode);
    by_scancode
        .filter(|keysym| is_media(*keysym))
        .or_else(|| keymap::key_to_keysym(key, location))
        .or_else(|| by_scancode.filter(|keysym| !keysym.is_modifier_key()))
}

/// Media keys have the same keysyms in every layout, so the default keymap answers for all.
fn keysym_of_scancode(scancode: u32) -> Option<Keysym> {
    thread_local! {
        static KEYMAP: Option<xkb::Keymap> = xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            "",
            "",
            "",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
    }

    // xkb counts key codes from 8.
    let keycode = xkb::Keycode::new(scancode.checked_add(8)?);
    KEYMAP.with(|keymap| {
        let syms = keymap.as_ref()?.key_get_syms_by_level(keycode, 0, 0);
        syms.first().copied()
    })
}

/// The block of keysyms that xkb names `XF86...`.
fn is_media(keysym: Keysym) -> bool {
    keysym.raw() >> 16 == 0x1008
}

/// A shortcut in words.
pub fn label(binding: &Binding) -> String {
    let Some(name) = binding.key.and_then(name) else {
        return binding.to_string();
    };

    let mut modifiers = binding.clone();
    modifiers.key = None;
    let modifiers = modifiers.to_string();
    if modifiers.is_empty() {
        name
    } else {
        format!("{modifiers}+{name}")
    }
}

/// The text of an input field in words. The field itself keeps the names of xkb.
pub fn label_of_input(input: &str) -> String {
    Binding::from_str_partial(input).map_or_else(|_| input.to_owned(), |binding| label(&binding))
}

/// What a media key is called; the other keys go by the names of xkb.
fn name(key: Keysym) -> Option<String> {
    Some(match key {
        Keysym::XF86_AudioRaiseVolume => fl!("media-key", "volume-up"),
        Keysym::XF86_AudioLowerVolume => fl!("media-key", "volume-down"),
        Keysym::XF86_AudioMute => fl!("media-key", "mute"),
        Keysym::XF86_AudioMicMute => fl!("media-key", "mic-mute"),
        Keysym::XF86_AudioPlay => fl!("media-key", "play"),
        Keysym::XF86_AudioPause => fl!("media-key", "pause"),
        Keysym::XF86_AudioStop => fl!("media-key", "stop"),
        Keysym::XF86_AudioPrev => fl!("media-key", "previous"),
        Keysym::XF86_AudioNext => fl!("media-key", "next"),
        Keysym::XF86_AudioRewind => fl!("media-key", "rewind"),
        Keysym::XF86_AudioForward => fl!("media-key", "fast-forward"),
        Keysym::XF86_AudioRecord => fl!("media-key", "record"),
        Keysym::XF86_AudioMedia => fl!("media-key", "player"),
        Keysym::XF86_MonBrightnessUp => fl!("media-key", "brightness-up"),
        Keysym::XF86_MonBrightnessDown => fl!("media-key", "brightness-down"),
        Keysym::XF86_KbdBrightnessUp => fl!("media-key", "keyboard-brightness-up"),
        Keysym::XF86_KbdBrightnessDown => fl!("media-key", "keyboard-brightness-down"),
        Keysym::XF86_KbdLightOnOff => fl!("media-key", "keyboard-light"),
        Keysym::XF86_TouchpadToggle => fl!("media-key", "touchpad"),
        Keysym::XF86_TouchpadOn => fl!("media-key", "touchpad-on"),
        Keysym::XF86_TouchpadOff => fl!("media-key", "touchpad-off"),
        Keysym::XF86_Calculator | Keysym::XF86_Calculater => fl!("media-key", "calculator"),
        Keysym::XF86_Calendar => fl!("media-key", "calendar"),
        Keysym::XF86_Mail => fl!("media-key", "mail"),
        Keysym::XF86_WWW => fl!("media-key", "browser"),
        Keysym::XF86_HomePage => fl!("media-key", "home-page"),
        Keysym::XF86_Search => fl!("media-key", "search"),
        Keysym::XF86_Favorites => fl!("media-key", "bookmarks"),
        Keysym::XF86_Back => fl!("media-key", "back"),
        Keysym::XF86_Forward => fl!("media-key", "forward"),
        Keysym::XF86_Refresh | Keysym::XF86_Reload => fl!("media-key", "refresh"),
        Keysym::XF86_Explorer => fl!("media-key", "files"),
        Keysym::XF86_MyComputer => fl!("media-key", "computer"),
        Keysym::XF86_Tools => fl!("media-key", "tools"),
        Keysym::XF86_WebCam => fl!("media-key", "camera"),
        Keysym::XF86_Display => fl!("media-key", "displays"),
        Keysym::XF86_Battery => fl!("media-key", "battery"),
        Keysym::XF86_WLAN => fl!("media-key", "wifi"),
        Keysym::XF86_Bluetooth => fl!("media-key", "bluetooth"),
        Keysym::XF86_RFKill => fl!("media-key", "airplane-mode"),
        Keysym::XF86_PowerOff | Keysym::XF86_PowerDown => fl!("media-key", "power"),
        Keysym::XF86_Sleep | Keysym::XF86_Standby => fl!("media-key", "sleep"),
        Keysym::XF86_Suspend => fl!("media-key", "suspend"),
        Keysym::XF86_Hibernate => fl!("media-key", "hibernate"),
        Keysym::XF86_ScreenSaver => fl!("media-key", "screen-lock"),
        Keysym::XF86_Eject => fl!("media-key", "eject"),
        _ => {
            return xkb::keysym_get_name(key)
                .strip_prefix("XF86")
                .map(str::to_owned);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_settings_config::shortcuts::Modifiers;
    use std::str::FromStr;

    /// The name of the keysym of a key that iced has no name for.
    fn pressed(physical: Physical) -> Option<String> {
        keysym(scancode(physical)?, Key::Unidentified, Location::Standard).map(xkb::keysym_get_name)
    }

    #[test]
    fn a_media_key_is_known_by_its_scan_code() {
        for (code, name) in [
            (113, "XF86AudioMute"),
            (115, "XF86AudioRaiseVolume"),
            (116, "XF86PowerOff"),
            (140, "XF86Calculator"),
            (142, "XF86Sleep"),
            (144, "XF86Explorer"),
            (155, "XF86Mail"),
            (171, "XF86Tools"),
            (172, "XF86HomePage"),
            (190, "XF86AudioMicMute"),
            (191, "XF86TouchpadToggle"),
            (227, "XF86Display"),
            (228, "XF86KbdLightOnOff"),
            (229, "XF86KbdBrightnessDown"),
            (230, "XF86KbdBrightnessUp"),
            (236, "XF86Battery"),
            (248, "XF86AudioMicMute"),
        ] {
            let physical = conversion::physical_key(PhysicalKey::from_scancode(code));
            assert_eq!(pressed(physical).as_deref(), Some(name), "{code}");
        }
    }

    #[test]
    fn no_media_key_loses_its_scan_code() {
        let media = |code: &u32| keysym_of_scancode(*code).is_some_and(is_media);
        let lost: Vec<u32> = (1..=720)
            .filter(media)
            .filter(|code| {
                let physical = conversion::physical_key(PhysicalKey::from_scancode(*code));
                scancode(physical) != Some(*code)
            })
            .collect();
        assert!(lost.is_empty(), "{lost:?}");
    }

    #[test]
    fn the_other_keys_go_by_their_names() {
        let key = |code, key| keysym(code, key, Location::Standard);
        assert_eq!(key(30, Key::Character("a".into())), Some(Keysym::a));
        // Q on a French keyboard is where A is on the default one.
        assert_eq!(key(30, Key::Character("q".into())), Some(Keysym::q));
        // A modifier that iced does not name is no key of a shortcut.
        assert_eq!(key(42, Key::Unidentified), None);
        assert_eq!(key(240, Key::Unidentified), None);
    }

    #[test]
    fn a_label_has_words_for_media_keys() {
        for (input, label) in [
            ("", ""),
            ("Super", "Super"),
            ("Super+Left", "Super+Left"),
            ("XF86AudioRaiseVolume", "Volume Up"),
            ("Super+Ctrl+XF86TouchpadToggle", "Super+Ctrl+Touchpad"),
            ("XF86Launch5", "Launch5"),
        ] {
            assert_eq!(label_of_input(input), label);
        }
    }

    #[test]
    fn every_media_key_can_be_read_back() {
        let mut keys = 0;
        for code in 1..=720 {
            let Some(key) = keysym_of_scancode(code).filter(|key| is_media(*key)) else {
                continue;
            };
            keys += 1;
            let binding = Binding::new(Modifiers::new(), Some(key));
            assert_eq!(
                Binding::from_str(&binding.to_string()),
                Ok(binding),
                "{code}"
            );
        }
        assert!(keys > 100, "{keys}");
    }
}
