// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: the user's terminal for `xdg-terminal-exec`, which programs outside the stack ask
//! for a terminal. It takes the first usable entry of `wmde-xdg-terminals.list`, the list of
//! the WMDE session, and the user's copy outranks every other list.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// `<desktop>-xdg-terminals.list`, `XDG_CURRENT_DESKTOP` of the session in lower case.
const LIST: &str = "wmde-xdg-terminals.list";

/// Puts the terminal `appid` first in the user's list and leaves the rest of it alone.
pub fn set_default(appid: &str) {
    let Some(path) = dirs::config_dir().map(|dir| dir.join(LIST)) else {
        tracing::error!("no config directory for {LIST}");
        return;
    };

    if let Err(why) = prefer_in_file(&path, &[appid, ".desktop"].concat()) {
        tracing::error!(
            ?why,
            ?path,
            "failed to set the terminal for xdg-terminal-exec"
        );
    }
}

fn prefer_in_file(path: &Path, entry: &str) -> io::Result<()> {
    if !is_entry_id(entry) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("xdg-terminal-exec does not accept the entry id {entry:?}"),
        ));
    }

    // A list that is there but cannot be read is an error, not an empty one: writing over it
    // would lose the lines of whoever put them there.
    let list = match std::fs::read_to_string(path) {
        Ok(list) => list,
        Err(why) if why.kind() == io::ErrorKind::NotFound => String::new(),
        Err(why) => return Err(why),
    };

    let preferred = prefer(&list, entry);
    if preferred == list {
        return Ok(());
    }

    replace(path, &preferred)
}

/// Replaces the file in one step, so that a reader sees the old list or the new one.
fn replace(path: &Path, content: &str) -> io::Result<()> {
    // The file behind a link is replaced, not the link.
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let dir = path.parent().map_or_else(PathBuf::new, Path::to_owned);
    std::fs::create_dir_all(&dir)?;

    let temporary = dir.join(format!(".{LIST}.{}", std::process::id()));
    let written = std::fs::File::create(&temporary)
        .and_then(|mut file| {
            if let Ok(metadata) = std::fs::metadata(&path) {
                file.set_permissions(metadata.permissions())?;
            }
            file.write_all(content.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, &path));

    if written.is_err() {
        _ = std::fs::remove_file(&temporary);
    }
    written
}

/// `list` with `entry` before every other entry. Comments, directives, the other entries and
/// the `+` and `-` marks keep their places.
fn prefer(list: &str, entry: &str) -> String {
    let mut lines: Vec<&str> = list.lines().filter(|line| line.trim() != entry).collect();
    let first = lines
        .iter()
        .position(|line| line.trim_start().starts_with(is_entry_start))
        .unwrap_or(lines.len());
    lines.insert(first, entry);

    let mut list = lines.join("\n");
    list.push('\n');
    list
}

/// How a line with an entry starts; anything else is a comment, a directive or a mark.
fn is_entry_start(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// What `xdg-terminal-exec` takes for a desktop entry id.
fn is_entry_id(entry: &str) -> bool {
    entry.starts_with(is_entry_start)
        && entry
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_list_gets_the_entry() {
        assert_eq!(prefer("", "kitty.desktop"), "kitty.desktop\n");
    }

    #[test]
    fn the_entry_goes_before_the_others_and_they_stay() {
        assert_eq!(
            prefer("foot.desktop\nfun.wmde.term.desktop\n", "kitty.desktop"),
            "kitty.desktop\nfoot.desktop\nfun.wmde.term.desktop\n"
        );
    }

    #[test]
    fn an_entry_already_listed_moves_up_once() {
        assert_eq!(
            prefer("foot.desktop\nkitty.desktop\n", "kitty.desktop"),
            "kitty.desktop\nfoot.desktop\n"
        );
    }

    #[test]
    fn comments_directives_marks_and_actions_keep_their_places() {
        let list = "# my terminals\n/execarg_strict\n-xterm.desktop\n\nfoot.desktop:new\n# end\n";
        assert_eq!(
            prefer(list, "kitty.desktop"),
            "# my terminals\n/execarg_strict\n-xterm.desktop\n\nkitty.desktop\nfoot.desktop:new\n# end\n"
        );
    }

    #[test]
    fn a_list_with_the_entry_first_does_not_change() {
        let list = "# mine\nkitty.desktop\nfoot.desktop\n";
        assert_eq!(prefer(list, "kitty.desktop"), list);
    }

    #[test]
    fn ids_the_script_discards_are_refused() {
        assert!(is_entry_id("fun.wmde.term.desktop"));
        assert!(is_entry_id("2048-qt.desktop"));
        assert!(!is_entry_id("my terminal.desktop"));
        assert!(!is_entry_id("-xterm.desktop"));
        assert!(!is_entry_id(".desktop"));
    }

    #[test]
    fn the_file_is_replaced_and_an_unreadable_one_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("wmde-xdg-terminals-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(LIST);

        prefer_in_file(&path, "foot.desktop").unwrap();
        prefer_in_file(&path, "kitty.desktop").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "kitty.desktop\nfoot.desktop\n"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert!(prefer_in_file(&path, "kitty.desktop").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe]);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
