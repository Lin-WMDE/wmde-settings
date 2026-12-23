//! Keys that changed their name since an archive was made.

use crate::keys::Entry;
use crate::version::Version;

/// A key that is called differently, or not at all, since a version of the stack.
///
/// Whoever renames or drops a key adds a line to [`MIGRATIONS`]. A component moving to the next
/// version of its config needs none: `cosmic-config` reads the previous one where the new one
/// has no key.
#[derive(Clone, Copy, Debug)]
pub struct Migration {
    /// The first version that knows only the new name.
    pub since: Version,
    /// Id and key.
    pub from: (&'static str, &'static str),
    pub to: Option<(&'static str, &'static str)>,
}

pub const MIGRATIONS: &[Migration] = &[];

/// Brings the keys of an archive made by `stack` to their names of today.
pub fn migrate(entries: &mut Vec<Entry>, stack: Version, migrations: &[Migration]) {
    for migration in migrations
        .iter()
        .filter(|migration| stack < migration.since)
    {
        let (id, key) = migration.from;
        let Some((new_id, new_key)) = migration.to else {
            entries.retain(|entry| !entry.is(id, key));
            continue;
        };
        // An archive that has both was written by something that already knew the new one.
        if entries.iter().any(|entry| entry.is(new_id, new_key)) {
            entries.retain(|entry| !entry.is(id, key));
            continue;
        }
        for entry in entries.iter_mut().filter(|entry| entry.is(id, key)) {
            new_id.clone_into(&mut entry.key.id);
            new_key.clone_into(&mut entry.key.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Key;

    fn entry(id: &str, key: &str, text: &str) -> Entry {
        Entry {
            key: Key {
                id: id.to_owned(),
                version: 1,
                key: key.to_owned(),
            },
            text: text.to_owned(),
        }
    }

    const RENAMED: Migration = Migration {
        since: Version::new(1, 12, 10),
        from: ("fun.wmde.Comp", "old"),
        to: Some(("fun.wmde.Comp", "new")),
    };
    const DROPPED: Migration = Migration {
        since: Version::new(1, 12, 10),
        from: ("fun.wmde.Comp", "gone"),
        to: None,
    };
    const RENAMED_AGAIN: Migration = Migration {
        since: Version::new(1, 13, 11),
        from: ("fun.wmde.Comp", "new"),
        to: Some(("fun.wmde.Tk", "newest")),
    };
    const ALL: [Migration; 3] = [RENAMED, DROPPED, RENAMED_AGAIN];

    #[test]
    fn an_old_key_takes_every_later_name() {
        let mut entries = vec![
            entry("fun.wmde.Comp", "old", "1"),
            entry("fun.wmde.Comp", "gone", "2"),
            entry("fun.wmde.Comp", "same", "3"),
        ];
        migrate(&mut entries, Version::new(1, 12, 9), &ALL);
        assert_eq!(
            entries,
            [
                entry("fun.wmde.Tk", "newest", "1"),
                entry("fun.wmde.Comp", "same", "3"),
            ]
        );
    }

    #[test]
    fn an_archive_that_knows_the_name_is_left_alone() {
        let mut entries = vec![entry("fun.wmde.Comp", "gone", "2")];
        migrate(&mut entries, Version::new(1, 12, 10), &ALL);
        assert_eq!(entries, [entry("fun.wmde.Comp", "gone", "2")]);
    }

    #[test]
    fn the_new_key_wins_over_the_old_one() {
        let mut entries = vec![
            entry("fun.wmde.Comp", "old", "1"),
            entry("fun.wmde.Comp", "new", "2"),
        ];
        migrate(&mut entries, Version::new(1, 12, 9), &[RENAMED]);
        assert_eq!(entries, [entry("fun.wmde.Comp", "new", "2")]);
    }
}
