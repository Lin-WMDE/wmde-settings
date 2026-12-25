// SPDX-License-Identifier: GPL-3.0-only

//! QEMU's bridge ACL, `/etc/qemu/bridge.conf`: what Settings reads to show whether virtual
//! machines may join a bridge, and the edits its root helper makes.
//!
//! `qemu-bridge-helper` reads the file line by line: `#` begins a comment, a line is a command
//! and its argument - `allow NAME|all`, `deny NAME|all`, `include FILE`. A bridge is allowed
//! when some rule allows it and none denies it, whatever their order. Settings writes only
//! `allow NAME` lines of its own and never `all`.

use std::path::Path;

/// The helper's ACL file.
pub const ACL_FILE: &str = "/etc/qemu/bridge.conf";

/// The root helper that edits [`ACL_FILE`], started through pkexec.
pub const HELPER_PATH: &str = "/usr/lib/wmde/wmde-net-helper";

/// Where distributions put QEMU's helper: Arch and Debian, then Fedora and openSUSE.
pub const QEMU_HELPERS: &[&str] = &[
    "/usr/lib/qemu/qemu-bridge-helper",
    "/usr/libexec/qemu-bridge-helper",
    "/usr/local/libexec/qemu-bridge-helper",
];

/// How deep `include` may go: the helper has no limit, and a loop would never end.
const INCLUDE_DEPTH: usize = 8;

/// The helper's exit codes.
pub mod exit {
    /// Wrong arguments or a bridge name the kernel would not take.
    pub const USAGE: u8 = 2;
    /// The file could not be read or written.
    pub const IO: u8 = 1;
}

/// QEMU's bridge helper is installed: without it the ACL means nothing.
pub fn qemu_installed() -> bool {
    QEMU_HELPERS.iter().any(|path| Path::new(path).exists())
}

/// A bridge name the helper accepts: what the kernel takes for a device, in a portable alphabet,
/// and not `all`, which the ACL reads as every bridge.
pub fn valid_name(name: &str) -> bool {
    (1..=15).contains(&name.len())
        && name != "."
        && name != ".."
        && name != "all"
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A rule of the ACL file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    Allow(String),
    AllowAll,
    Deny(String),
    DenyAll,
}

/// What the ACL says about one bridge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Access {
    /// QEMU lets virtual machines join the bridge.
    pub allowed: bool,
    /// The main file has an `allow NAME` line of its own for it: the part Settings controls.
    pub own_line: bool,
}

impl Access {
    /// Letting virtual machines use the bridge, or no longer letting them, changes the file.
    #[must_use]
    pub fn needs_edit(self, allow: bool) -> bool {
        if allow {
            !self.allowed && !self.own_line
        } else {
            self.own_line
        }
    }
}

/// The rules of the file at `path` and of the files it includes, in order. `read` reads a
/// file; a missing main file reads as empty.
///
/// # Errors
///
/// A file cannot be read, includes go deeper than [`INCLUDE_DEPTH`], or a line is one the helper
/// would refuse - then QEMU refuses every bridge.
pub fn parse(
    path: &Path,
    read: &mut dyn FnMut(&Path) -> std::io::Result<String>,
) -> Result<Vec<Rule>, String> {
    let mut rules = Vec::new();
    parse_into(path, read, 0, &mut rules)?;
    Ok(rules)
}

fn parse_into(
    path: &Path,
    read: &mut dyn FnMut(&Path) -> std::io::Result<String>,
    depth: usize,
    rules: &mut Vec<Rule>,
) -> Result<(), String> {
    if depth > INCLUDE_DEPTH {
        return Err(format!(
            "{} includes files deeper than {INCLUDE_DEPTH}",
            path.display()
        ));
    }

    let text = read(path).map_err(|why| format!("{}: {why}", path.display()))?;
    for line in text.lines() {
        let Some((command, argument)) = directive(line) else {
            continue;
        };
        match (command, argument) {
            (_, "") => {
                return Err(format!(
                    "{}: '{}' has no argument",
                    path.display(),
                    line.trim()
                ));
            }
            ("allow", "all") => rules.push(Rule::AllowAll),
            ("allow", name) => rules.push(Rule::Allow(name.to_owned())),
            ("deny", "all") => rules.push(Rule::DenyAll),
            ("deny", name) => rules.push(Rule::Deny(name.to_owned())),
            ("include", file) => parse_into(Path::new(file), read, depth + 1, rules)?,
            _ => {
                return Err(format!(
                    "{}: '{}' is no rule QEMU knows",
                    path.display(),
                    line.trim()
                ));
            }
        }
    }

    Ok(())
}

/// The command and argument of a line, without its comment; `None` for an empty line.
fn directive(line: &str) -> Option<(&str, &str)> {
    let line = line.split('#').next().unwrap_or_default().trim();
    if line.is_empty() {
        return None;
    }
    Some(
        line.split_once(char::is_whitespace)
            .map_or((line, ""), |(command, argument)| (command, argument.trim())),
    )
}

/// QEMU lets virtual machines join `bridge`: some rule allows it and none denies it.
pub fn allowed(rules: &[Rule], bridge: &str) -> bool {
    let allow = rules.iter().any(|rule| {
        matches!(rule, Rule::AllowAll) || matches!(rule, Rule::Allow(name) if name == bridge)
    });
    let deny = rules.iter().any(|rule| {
        matches!(rule, Rule::DenyAll) || matches!(rule, Rule::Deny(name) if name == bridge)
    });
    allow && !deny
}

/// The main file has an `allow NAME` line for `bridge`.
pub fn has_own_line(text: &str, bridge: &str) -> bool {
    text.lines().any(|line| is_own_line(line, bridge))
}

fn is_own_line(line: &str, bridge: &str) -> bool {
    directive(line) == Some(("allow", bridge))
}

/// The main file with an `allow NAME` line for `bridge` appended; `None` when it has one.
pub fn with_allow(text: &str, bridge: &str) -> Option<String> {
    if has_own_line(text, bridge) {
        return None;
    }

    let mut text = text.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("allow ");
    text.push_str(bridge);
    text.push('\n');
    Some(text)
}

/// The main file without its `allow NAME` lines for `bridge`, every other byte kept; `None`
/// when it has none.
pub fn without_allow(text: &str, bridge: &str) -> Option<String> {
    let kept: String = text
        .split_inclusive('\n')
        .filter(|line| !is_own_line(line, bridge))
        .collect();
    (kept.len() != text.len()).then_some(kept)
}

/// What the ACL file says about each of `bridges`, read as the current user.
///
/// # Errors
///
/// The file or one it includes cannot be read, or holds a line QEMU would refuse.
pub fn access(bridges: &[&str]) -> Result<Vec<Access>, String> {
    let main = Path::new(ACL_FILE);
    let mut main_text = String::new();
    let mut read = |path: &Path| match std::fs::read_to_string(path) {
        Ok(text) => {
            if path == main {
                main_text.clone_from(&text);
            }
            Ok(text)
        }
        Err(why) if why.kind() == std::io::ErrorKind::NotFound && path == main => Ok(String::new()),
        Err(why) => Err(why),
    };

    let rules = parse(main, &mut read)?;
    Ok(bridges
        .iter()
        .map(|bridge| Access {
            allowed: allowed(&rules, bridge),
            own_line: has_own_line(&main_text, bridge),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(files: &[(&str, &str)]) -> Result<Vec<Rule>, String> {
        let mut read = |path: &Path| {
            files
                .iter()
                .find(|(name, _)| Path::new(name) == path)
                .map(|(_, text)| (*text).to_owned())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        };
        parse(Path::new(files[0].0), &mut read)
    }

    #[test]
    fn rules_follow_includes_and_skip_comments() {
        let rules = rules(&[
            (
                "/etc/qemu/bridge.conf",
                "allow br0  # the LAN\n\n  allow virbr0\ninclude /etc/qemu/user.conf\n",
            ),
            ("/etc/qemu/user.conf", "# nothing but\ndeny br1\n"),
        ])
        .unwrap();
        assert_eq!(
            rules,
            [
                Rule::Allow("br0".into()),
                Rule::Allow("virbr0".into()),
                Rule::Deny("br1".into())
            ]
        );
    }

    #[test]
    fn unknown_lines_and_loops_are_refused() {
        assert!(rules(&[("/a", "permit br0\n")]).is_err());
        assert!(rules(&[("/a", "allow\n")]).is_err());
        assert!(rules(&[("/a", "include /a\n")]).is_err());
        assert!(rules(&[("/a", "include /missing\n")]).is_err());
    }

    #[test]
    fn a_deny_always_wins() {
        let allow = [Rule::Allow("br0".into())];
        assert!(allowed(&allow, "br0"));
        assert!(!allowed(&allow, "br1"));
        assert!(allowed(&[Rule::AllowAll], "br1"));
        assert!(!allowed(
            &[Rule::Deny("br0".into()), Rule::Allow("br0".into())],
            "br0"
        ));
        assert!(!allowed(&[Rule::Allow("br0".into()), Rule::DenyAll], "br0"));
    }

    #[test]
    fn only_a_change_of_the_file_needs_the_helper() {
        let access = |allowed, own_line| Access { allowed, own_line };
        assert!(access(false, false).needs_edit(true));
        assert!(!access(true, true).needs_edit(true));
        // `allow all` covers the bridge.
        assert!(!access(true, false).needs_edit(true));
        // The line is there, a `deny` outweighs it.
        assert!(!access(false, true).needs_edit(true));
        assert!(access(true, true).needs_edit(false));
        assert!(!access(true, false).needs_edit(false));
    }

    #[test]
    fn allowing_appends_one_line() {
        assert_eq!(with_allow("", "br0").as_deref(), Some("allow br0\n"));
        assert_eq!(
            with_allow("allow virbr0", "br0").as_deref(),
            Some("allow virbr0\nallow br0\n")
        );
        assert_eq!(with_allow("allow br0 # mine\n", "br0"), None);
        assert_eq!(
            with_allow("allow br01\n", "br0").as_deref(),
            Some("allow br01\nallow br0\n")
        );
    }

    #[test]
    fn revoking_keeps_every_other_byte() {
        let text =
            "# header\r\nallow virbr0\n  allow br0  # mine\ninclude /etc/qemu/user.conf\nallow br0";
        assert_eq!(
            without_allow(text, "br0").as_deref(),
            Some("# header\r\nallow virbr0\ninclude /etc/qemu/user.conf\n")
        );
        assert_eq!(without_allow("allow br01\nallow all\n", "br0"), None);
    }

    #[test]
    fn names() {
        assert!(valid_name("br0"));
        assert!(valid_name("enp0s31f6.4094"));
        assert!(!valid_name("all-but-too-long1"));
        assert!(!valid_name(""));
        assert!(!valid_name(".."));
        assert!(!valid_name("br0 all"));
        assert!(!valid_name("../x"));
        assert!(!valid_name("all"));
        assert!(valid_name("all0"));
    }
}
