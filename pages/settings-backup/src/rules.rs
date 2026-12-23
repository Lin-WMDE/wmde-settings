//! What belongs in an archive.
//!
//! Every key of a WMDE component goes in, a new one by itself. What must not travel is listed
//! here, so whoever adds a key holding a secret, a device or a history adds it to these lists.

/// Only the ids of WMDE: a third party applet may keep an API key among its settings.
pub const PREFIX: &str = "fun.wmde.";

pub(crate) const COMPOSITOR: &str = "fun.wmde.Comp";

/// Components left out whole, together with ids under them.
const EXCLUDED_IDS: [&str; 4] = [
    // Networks and VPN, with their secrets.
    "fun.wmde.NetworkProfiles",
    // Holds the certificates of VPN servers the user chose to trust. An archive from someone
    // else would bring their trust along.
    "fun.wmde.AppletNetwork",
    // Devices of this machine.
    "fun.wmde.Audio",
    // Who logged in to what on this machine.
    "fun.wmde.Greeter",
];

/// Keys left out of components that otherwise go in.
const EXCLUDED_KEYS: [(&str, &str); 3] = [
    // Tied to a monitor, and written by the compositor itself.
    (COMPOSITOR, "pinned_workspaces"),
    // What was launched.
    ("fun.wmde.start-menu", "recent_applications"),
    // The folder opened last.
    ("fun.wmde.Viewer", "last_dir"),
];

/// The longest name a file system takes.
const MAX_NAME: usize = 255;

/// Whether a key belongs in an archive.
#[must_use]
pub fn is_included(id: &str, key: &str) -> bool {
    is_ours(id)
        && !EXCLUDED_IDS.iter().any(|excluded| {
            id.strip_prefix(excluded)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
        && !EXCLUDED_KEYS.contains(&(id, key))
}

pub(crate) fn is_ours(id: &str) -> bool {
    id.len() > PREFIX.len() && id.starts_with(PREFIX)
}

/// Whether a config id or a key can be a file name here. A theme is saved under its own name, so
/// letters are of any script.
pub(crate) fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('.')
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_key_of_a_component_goes_in_by_itself() {
        assert!(is_included("fun.wmde.Comp", "a_key_of_tomorrow"));
        assert!(is_included("fun.wmde.ComponentOfTomorrow", "any"));
        assert!(is_included("fun.wmde.Panel.Panel2", "output"));
    }

    #[test]
    fn network_devices_and_history_stay_out() {
        for (id, key) in [
            ("fun.wmde.NetworkProfiles", "profiles"),
            ("fun.wmde.NetworkProfiles.Office", "profile"),
            ("fun.wmde.AppletNetwork", "openconnect_servercerts"),
            ("fun.wmde.AppletNetwork", "anything"),
            ("fun.wmde.Audio", "listen"),
            ("fun.wmde.Greeter", "users"),
            ("fun.wmde.Comp", "pinned_workspaces"),
            ("fun.wmde.start-menu", "recent_applications"),
            ("fun.wmde.Viewer", "last_dir"),
        ] {
            assert!(!is_included(id, key), "{id}/{key}");
        }
    }

    #[test]
    fn an_exclusion_does_not_reach_a_longer_name() {
        assert!(is_included("fun.wmde.AudioSomething", "key"));
        assert!(is_included("fun.wmde.AppletAudio", "key"));
    }

    #[test]
    fn other_programs_stay_out() {
        assert!(!is_included("com.example.Applet", "api_key"));
        assert!(!is_included("fun.wmde", "key"));
        assert!(!is_included("fun.wmde.", "key"));
        assert!(!is_included("fun.wmdeother.Applet", "key"));
    }

    #[test]
    fn a_name_is_one_plain_file_name() {
        for name in ["output.HDMI-A-1", "same-on-all", "is_dark", "моя-тема"] {
            assert!(is_name(name), "{name}");
        }
        for name in [
            "", ".", "..", ".hidden", "a/b", "a\\b", "a b", "a\0b", "a\n",
        ] {
            assert!(!is_name(name), "{name:?}");
        }
        assert!(!is_name(&"a".repeat(256)));
    }
}
