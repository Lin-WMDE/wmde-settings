//! What changes in the text of a key on its way to another machine.
//!
//! Only the insides of string literals change: paths of this user become tokens, and passwords
//! are cut out of addresses. The tokens are part of the archive format:
//!
//! | Token | Stands for |
//! |---|---|
//! | `{wmde:home}` | the home directory |
//! | `{wmde:runtime}` | the runtime directory, `/run/user/<uid>` |
//! | `{wmde:files}` | the archive's own `data` directory: at the start of a string, in the settings of wallpapers only |
//! | `{wmde:literal}` | the text `{wmde:` itself |

use std::collections::{BTreeMap, BTreeSet};

const OPEN: &str = "{wmde:";
const HOME: &str = "home";
const RUNTIME: &str = "runtime";
const FILES: &str = "files";
const LITERAL: &str = "literal";

/// Why a text cannot be taken.
#[derive(Debug, Eq, PartialEq)]
pub enum TextError {
    /// A string, a character or a comment that does not end.
    Unclosed,
    /// A string literal RON does not take.
    BadString,
    /// `{wmde:` that is none of the tokens, or not closed.
    UnknownToken,
    /// `{wmde:files}` naming a file the archive does not list.
    UnknownFile(String),
}

impl std::fmt::Display for TextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unclosed => f.write_str("a string, a character or a comment is not closed"),
            Self::BadString => f.write_str("a string cannot be read"),
            Self::UnknownToken => f.write_str("a string holds an unknown {wmde:} token"),
            Self::UnknownFile(path) => write!(f, "a string names a file not listed: {path:.200}"),
        }
    }
}

/// Runs `change` over every string of a RON text. A string it leaves alone keeps its spelling,
/// everything between the strings is copied, and comments are dropped: the stack writes none,
/// and what a person noted there is not a setting.
fn map_strings(
    text: &str,
    mut change: impl FnMut(&str) -> Result<Option<String>, TextError>,
) -> Result<String, TextError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // The last character copied belongs to a name or a number, so a letter after it opens
    // no raw string.
    let mut in_word = false;
    while let Some(first) = rest.chars().next() {
        if rest.starts_with("//") {
            rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
            in_word = false;
            continue;
        }
        if rest.starts_with("/*") {
            rest = &rest[block_comment_len(rest)?..];
            // Two words a comment kept apart stay apart.
            out.push(' ');
            in_word = false;
            continue;
        }
        if let Some(string) = string_literal(rest, in_word)? {
            let literal = &rest[..string.len];
            if string.bytes {
                out.push_str(literal);
            } else {
                let value = ron::from_str::<String>(literal).map_err(|_| TextError::BadString)?;
                match change(&value)? {
                    Some(changed) => out.push_str(&quoted(&changed)?),
                    None => out.push_str(literal),
                }
            }
            rest = &rest[string.len..];
            in_word = false;
            continue;
        }
        let len = if first == '\'' {
            char_literal_len(rest)?
        } else {
            first.len_utf8()
        };
        out.push_str(&rest[..len]);
        rest = &rest[len..];
        in_word = first.is_alphanumeric() || first == '_';
    }
    Ok(out)
}

fn quoted(text: &str) -> Result<String, TextError> {
    ron::ser::to_string(text).map_err(|_| TextError::BadString)
}

struct Literal {
    len: usize,
    bytes: bool,
}

/// The string literal `text` starts with: `"..."`, `r"..."`, `r#"..."#`, and the same as bytes.
fn string_literal(text: &str, in_word: bool) -> Result<Option<Literal>, TextError> {
    let after_b = if in_word {
        None
    } else {
        text.strip_prefix('b')
    };
    let bytes = after_b.is_some();
    let body = after_b.unwrap_or(text);
    let prefix = text.len() - body.len();

    if let Some(raw) = body.strip_prefix('r').filter(|_| !in_word) {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        // `r#name` is a name, not a string.
        let Some(content) = raw[hashes..].strip_prefix('"') else {
            return Ok(None);
        };
        let close = format!("\"{}", "#".repeat(hashes));
        let end = content.find(&close).ok_or(TextError::Unclosed)?;
        return Ok(Some(Literal {
            len: prefix + 1 + hashes + 1 + end + close.len(),
            bytes,
        }));
    }

    let Some(content) = body.strip_prefix('"') else {
        return Ok(None);
    };
    let end = closing(content, '"').ok_or(TextError::Unclosed)?;
    Ok(Some(Literal {
        len: prefix + 1 + end + 1,
        bytes,
    }))
}

/// Where `quote` closes, past escaped characters.
fn closing(content: &str, quote: char) -> Option<usize> {
    let mut chars = content.char_indices();
    while let Some((at, ch)) = chars.next() {
        if ch == '\\' {
            chars.next();
        } else if ch == quote {
            return Some(at);
        }
    }
    None
}

fn char_literal_len(text: &str) -> Result<usize, TextError> {
    // `'''` is the quote itself, unescaped.
    if text.starts_with("'''") {
        return Ok(3);
    }
    closing(&text[1..], '\'')
        .map(|end| end + 2)
        .ok_or(TextError::Unclosed)
}

/// The length of a block comment. They nest in RON.
fn block_comment_len(text: &str) -> Result<usize, TextError> {
    let mut depth = 0_usize;
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        if rest.starts_with("/*") {
            depth += 1;
            at += 2;
        } else if rest.starts_with("*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return Ok(at);
            }
        } else {
            at += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    Err(TextError::Unclosed)
}

/// Turns the texts of this machine into those of an archive.
#[derive(Debug, Default)]
pub struct Packer {
    home: Option<String>,
    runtime: Option<String>,
    /// Paths of files the archive carries, and where in its `data` they are.
    files: BTreeMap<String, String>,
    strip_passwords: bool,
    /// How many addresses lost their password.
    pub passwords: usize,
}

impl Packer {
    #[must_use]
    pub fn new(home: &str, runtime: &str, strip_passwords: bool) -> Self {
        // An empty directory or the root would be found in every path.
        let directory = |path: &str| {
            let path = path.trim_end_matches('/');
            (path.starts_with('/')).then(|| path.to_owned())
        };
        Self {
            home: directory(home),
            runtime: directory(runtime),
            files: BTreeMap::new(),
            strip_passwords,
            passwords: 0,
        }
    }

    #[must_use]
    pub fn with_files(mut self, files: BTreeMap<String, String>) -> Self {
        self.files = files;
        self
    }

    /// `pictures`: the text is about wallpapers, and a carried file is that file. Elsewhere the
    /// same path is just a path, such as a bookmark of the folder with the slideshow.
    pub fn text(&mut self, text: &str, pictures: bool) -> Result<String, TextError> {
        map_strings(text, |string| {
            let packed = match self.files.get(string).filter(|_| pictures) {
                Some(path) => format!("{OPEN}{FILES}}}/{}", escape(path)),
                None => self.string(string),
            };
            Ok((packed != string).then_some(packed))
        })
    }

    pub fn string(&mut self, string: &str) -> String {
        if self.strip_passwords
            && let Some((stripped, count)) = without_passwords(string)
        {
            self.passwords += count;
            return self.tokens(&stripped);
        }
        self.tokens(string)
    }

    fn tokens(&self, string: &str) -> String {
        let mut out = String::with_capacity(string.len());
        let mut at = 0;
        while let Some(ch) = string[at..].chars().next() {
            let rest = &string[at..];
            if rest.starts_with(OPEN) {
                push_token(&mut out, LITERAL);
                at += OPEN.len();
                continue;
            }
            let directory = [(&self.home, HOME), (&self.runtime, RUNTIME)]
                .into_iter()
                .filter_map(|(path, token)| Some((path.as_deref()?, token)))
                .find(|(path, _)| {
                    rest.strip_prefix(path).is_some_and(ends_path) && starts_path(&string[..at])
                });
            if let Some((path, token)) = directory {
                push_token(&mut out, token);
                at += path.len();
                continue;
            }
            out.push(ch);
            at += ch.len_utf8();
        }
        out
    }
}

fn push_token(out: &mut String, token: &str) {
    out.push_str(OPEN);
    out.push_str(token);
    out.push('}');
}

fn escape(text: &str) -> String {
    text.replace(OPEN, "{wmde:literal}")
}

/// Whether the name of a directory ends before `rest`: `/home/anna` is not in `/home/annabel`.
fn ends_path(rest: &str) -> bool {
    rest.chars()
        .next()
        .is_none_or(|ch| !(ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '+')))
}

/// Whether an absolute path of this machine can start after `before`. `/mnt/home/anna` and
/// `sftp://server/home/anna` hold the same letters and are other places.
fn starts_path(before: &str) -> bool {
    let Some(last) = before.chars().next_back() else {
        return true;
    };
    // An option with its value glued on, `-I/home/anna/include`.
    let word = before
        .rsplit(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\''))
        .next()
        .unwrap_or_default();
    if word.len() == 2 && word.starts_with('-') && last.is_ascii_alphabetic() {
        return true;
    }
    match last {
        '/' => before.ends_with("file://"),
        // A list of directories, `/usr/bin:/home/anna/bin`, and not `server:/home/anna`.
        ':' => {
            let list = &before[..before.len() - 1];
            let word = list
                .rsplit(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | '=' | ',' | ';' | '(')
                })
                .next()
                .unwrap_or_default();
            word.is_empty()
                || word.starts_with('$')
                || (word.contains('/') && !word.contains("://"))
        }
        _ => {
            last.is_whitespace()
                || matches!(
                    last,
                    '"' | '\''
                        | '`'
                        | '='
                        | ','
                        | ';'
                        | '('
                        | '['
                        | '{'
                        | '<'
                        | '>'
                        | '|'
                        | '&'
                        | '@'
                )
        }
    }
}

/// The text with the passwords of `scheme://user:password@host` cut out, if there are any.
fn without_passwords(text: &str) -> Option<(String, usize)> {
    const SEPARATOR: &str = "://";

    let mut out = String::with_capacity(text.len());
    let mut count = 0;
    let mut done = 0;
    while let Some(found) = text[done..].find(SEPARATOR) {
        let scheme_end = done + found;
        let start = scheme_end + SEPARATOR.len();
        out.push_str(&text[done..start]);
        done = start;

        let word = address(&text[..scheme_end], &text[start..]);
        let authority = &word[..word.find(['/', '?', '#']).unwrap_or(word.len())];
        let at = authority.rfind('@').or_else(|| {
            // A password may hold a slash nobody encoded. A colon followed by anything but a
            // port says so.
            let port = authority
                .split_once(':')
                .filter(|_| !authority.starts_with('['))?
                .1;
            port.bytes()
                .any(|byte| !byte.is_ascii_digit())
                .then(|| word.rfind('@'))
                .flatten()
        });
        if let Some(at) = at
            && let Some(colon) = word[..at].find(':')
        {
            out.push_str(&word[..colon]);
            done = start + at;
            count += 1;
        }
    }
    out.push_str(&text[done..]);
    (count > 0).then_some((out, count))
}

/// The address `after` starts with, past its scheme, which `before` ends with. What it is
/// enclosed in says where it ends: a password may hold a quote or a space nobody encoded.
fn address<'a>(before: &str, after: &'a str) -> &'a str {
    let opening = before
        .trim_end_matches(|ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        .chars()
        .next_back();
    let end = match opening {
        // The string is the address and nothing else.
        None => None,
        Some('<') => after.find('>'),
        Some(quote @ ('"' | '\'' | '`')) => {
            after.match_indices(quote).map(|(at, _)| at).find(|at| {
                // `'\''` is a quote inside of quotes, and neither of its three ends them.
                let next = after[at + 1..].chars().next();
                next.is_none_or(|ch| !ch.is_alphanumeric() && ch != '\\')
                    && !(quote == '\'' && after[..*at].ends_with('\\'))
            })
        }
        Some(_) => after.find(|ch: char| ch.is_whitespace() || matches!(ch, '<' | '>')),
    };
    &after[..end.unwrap_or(after.len())]
}

/// Turns the texts of an archive into those of this machine.
#[derive(Debug)]
pub struct Unpacker {
    home: String,
    runtime: String,
    /// Where the files of the archive's `data` went.
    files: BTreeMap<String, String>,
    /// The files the texts name.
    pub used: BTreeSet<String>,
}

impl Unpacker {
    #[must_use]
    pub fn new(home: &str, runtime: &str, files: BTreeMap<String, String>) -> Self {
        Self {
            home: home.trim_end_matches('/').to_owned(),
            runtime: runtime.trim_end_matches('/').to_owned(),
            files,
            used: BTreeSet::new(),
        }
    }

    /// `pictures`: the text is about wallpapers and may name the files of the archive.
    pub fn text(&mut self, text: &str, pictures: bool) -> Result<String, TextError> {
        map_strings(text, |string| {
            if !string.contains(OPEN) {
                return Ok(None);
            }
            match string.strip_prefix("{wmde:files}/").filter(|_| pictures) {
                Some(path) => self.file(path),
                None => self.string(string),
            }
            .map(Some)
        })
    }

    fn file(&mut self, path: &str) -> Result<String, TextError> {
        let path = tokens_out(path, |token| (token == LITERAL).then_some(OPEN))?;
        let Some(target) = self.files.get(&path) else {
            return Err(TextError::UnknownFile(path));
        };
        self.used.insert(path);
        Ok(target.clone())
    }

    pub fn string(&self, string: &str) -> Result<String, TextError> {
        tokens_out(string, |token| match token {
            HOME => Some(self.home.as_str()),
            RUNTIME => Some(self.runtime.as_str()),
            LITERAL => Some(OPEN),
            _ => None,
        })
    }
}

/// One pass from left to right: what a token stands for is not looked at again.
fn tokens_out<'a>(
    text: &str,
    value: impl Fn(&str) -> Option<&'a str>,
) -> Result<String, TextError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(found) = rest.find(OPEN) {
        out.push_str(&rest[..found]);
        let token = &rest[found + OPEN.len()..];
        let end = token.find('}').ok_or(TextError::UnknownToken)?;
        out.push_str(value(&token[..end]).ok_or(TextError::UnknownToken)?);
        rest = &token[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANNA: &str = "/home/anna";
    const RUN_ANNA: &str = "/run/user/1000";

    fn packer() -> Packer {
        Packer::new(ANNA, RUN_ANNA, true)
    }

    fn pack(string: &str) -> String {
        packer().string(string)
    }

    fn unpack(string: &str) -> Result<String, TextError> {
        Unpacker::new("/home/petro", "/run/user/1001", BTreeMap::new()).string(string)
    }

    #[test]
    fn the_home_directory_follows_the_user() {
        for (here, archived, there) in [
            (ANNA, "{wmde:home}", "/home/petro"),
            (
                "/home/anna/Pictures/a.jpg",
                "{wmde:home}/Pictures/a.jpg",
                "/home/petro/Pictures/a.jpg",
            ),
            (
                "file:///home/anna/a",
                "file://{wmde:home}/a",
                "file:///home/petro/a",
            ),
            (
                "foot --config=/home/anna/foot.ini '/home/anna/b c'",
                "foot --config={wmde:home}/foot.ini '{wmde:home}/b c'",
                "foot --config=/home/petro/foot.ini '/home/petro/b c'",
            ),
            (
                "cc -I/home/anna/include a-I/home/anna",
                "cc -I{wmde:home}/include a-I/home/anna",
                "cc -I/home/petro/include a-I/home/anna",
            ),
            (
                "PATH=/usr/bin:/home/anna/bin:$HOME/x:/home/anna run",
                "PATH=/usr/bin:{wmde:home}/bin:$HOME/x:{wmde:home} run",
                "PATH=/usr/bin:/home/petro/bin:$HOME/x:/home/petro run",
            ),
            (
                "/run/user/1000/gvfs/smb-share:server=nas",
                "{wmde:runtime}/gvfs/smb-share:server=nas",
                "/run/user/1001/gvfs/smb-share:server=nas",
            ),
        ] {
            assert_eq!(pack(here), archived);
            assert_eq!(unpack(archived).as_deref(), Ok(there));
        }
    }

    #[test]
    fn a_path_that_only_looks_like_home_stays() {
        for path in [
            "/home/annabel/a",
            "/home/anna-old",
            "/home/anna.bak",
            "/mnt/home/anna/a",
            "sftp://server/home/anna/a",
            "scp a.txt server:/home/anna/a",
            "$PREFIX/home/anna",
            "home/anna",
        ] {
            assert_eq!(pack(path), path);
        }
    }

    #[test]
    fn a_home_of_nothing_is_not_looked_for() {
        for home in ["", "/", "relative"] {
            let mut packer = Packer::new(home, "", false);
            assert_eq!(packer.string("/usr/bin/foot"), "/usr/bin/foot");
        }
        assert_eq!(
            Packer::new("/home/anna/", "", false).string("/home/anna/a"),
            "{wmde:home}/a"
        );
    }

    #[test]
    fn text_that_looks_like_a_token_comes_back_as_it_was() {
        for string in [
            "{wmde:",
            "{wmde:home}",
            "{wmde:home}/Pictures",
            "{wmde:runtime} {wmde:files}/wallpapers/1/a.jpg",
            "{wmde:literal}",
            "{wmde:literal}home}",
            "{wmde:{wmde:home}}",
            "{wmde:whatever}",
            "{{wmde:}}",
            "{wmde",
            "wmde:home}",
            "a quote \" and a backslash \\ and \\\" both",
            "Фото й обої / їжак",
            "tab\tand\nline",
            "",
        ] {
            let archived = pack(string);
            assert_eq!(unpack(&archived).as_deref(), Ok(string), "{archived}");

            // Through a whole key, with the quoting of RON.
            let key = ron::ser::to_string(&vec![string]).unwrap();
            let archived = packer().text(&key, true).unwrap();
            let back = Unpacker::new(ANNA, RUN_ANNA, BTreeMap::new())
                .text(&archived, true)
                .unwrap();
            assert_eq!(ron::from_str::<Vec<String>>(&back).unwrap(), [string]);
        }
        assert_eq!(pack("{wmde:home}"), "{wmde:literal}home}");
    }

    #[test]
    fn archiving_twice_is_undone_twice() {
        let once = pack("{wmde:home} /home/anna");
        let twice = pack(&once);
        assert_ne!(once, twice);
        assert_eq!(unpack(&twice).unwrap(), once);
    }

    #[test]
    fn an_unknown_token_is_refused() {
        for string in [
            "{wmde:tomorrow}",
            "{wmde:}",
            "{wmde:home",
            "{wmde:HOME}",
            "a {wmde:",
            // Only at the start of a string, and only followed by a path.
            "file://{wmde:files}/wallpapers/1/a.jpg",
            "{wmde:files}",
            "{wmde:files}wallpapers",
        ] {
            assert_eq!(unpack(string), Err(TextError::UnknownToken), "{string}");
            let key = ron::ser::to_string(string).unwrap();
            let mut unpacker = Unpacker::new("/home/petro", "", BTreeMap::new());
            assert_eq!(
                unpacker.text(&key, true),
                Err(TextError::UnknownToken),
                "{string}"
            );
        }
    }

    #[test]
    fn a_carried_file_is_named_by_its_place_in_the_archive() {
        let quoted = |text: &str| ron::ser::to_string(text).unwrap();
        let there = "/home/anna/{wmde:home}.jpg";
        let place = "wallpapers/1/{wmde:home}.jpg";
        let mut packer =
            packer().with_files(BTreeMap::from([(there.to_owned(), place.to_owned())]));
        let archived = packer.text(&quoted(there), true).unwrap();
        assert_eq!(
            archived,
            quoted("{wmde:files}/wallpapers/1/{wmde:literal}home}.jpg")
        );
        // Not about wallpapers, or a longer text: a path like any other.
        assert_eq!(
            packer.text(&quoted(there), false).unwrap(),
            quoted("{wmde:home}/{wmde:literal}home}.jpg")
        );
        assert_eq!(
            packer.text(&quoted(&format!("feh {there}")), true).unwrap(),
            quoted("feh {wmde:home}/{wmde:literal}home}.jpg")
        );

        let here = "/data/{wmde:home}.jpg";
        let files = BTreeMap::from([(place.to_owned(), here.to_owned())]);
        let mut unpacker = Unpacker::new("/home/petro", "", files);
        assert_eq!(unpacker.text(&archived, true).unwrap(), quoted(here));
        assert_eq!(unpacker.used, BTreeSet::from([place.to_owned()]));
        assert_eq!(
            unpacker.text(&archived, false),
            Err(TextError::UnknownToken)
        );
        assert_eq!(
            unpacker.text(&quoted("{wmde:files}/wallpapers/2/b.jpg"), true),
            Err(TextError::UnknownFile("wallpapers/2/b.jpg".to_owned()))
        );
    }

    #[test]
    fn a_password_does_not_leave_the_machine() {
        for (address, archived) in [
            ("smb://anna:secret@nas/share", "smb://anna@nas/share"),
            (
                "smb://HOME;anna:secret@nas/share",
                "smb://HOME;anna@nas/share",
            ),
            ("sftp://anna:s:e:c@[::1]:22/", "sftp://anna@[::1]:22/"),
            ("ftp://anna:sec@ret@nas/", "ftp://anna@nas/"),
            ("smb://anna:sec/ret@nas/share", "smb://anna@nas/share"),
            ("smb://:secret@nas/", "smb://@nas/"),
            ("smb://anna:sec'ret@nas/share", "smb://anna@nas/share"),
            ("smb://anna:sec ret@nas/share", "smb://anna@nas/share"),
            (
                "smb://anna:a@one/ smb://b:c@two/",
                "smb://anna@one/ smb://b@two/",
            ),
            (
                "gio mount \"smb://anna:sec'ret@nas/\"",
                "gio mount \"smb://anna@nas/\"",
            ),
            (
                "gio mount smb://anna:sec'ret@nas/",
                "gio mount smb://anna@nas/",
            ),
            (
                "gio mount 'smb://anna:sec'\\''ret@nas/' <smb://a:b@c>",
                "gio mount 'smb://anna@nas/' <smb://a@c>",
            ),
            (
                "sh -c 'curl https://a:b@one/ http://c:d@two/'",
                "sh -c 'curl https://a@one/ http://c@two/'",
            ),
        ] {
            let mut packer = packer();
            assert_eq!(packer.string(address), archived);
            assert!(packer.passwords > 0);
        }
    }

    #[test]
    fn an_address_without_a_password_stays() {
        for address in [
            "smb://nas/share",
            "sftp://anna@nas:22/a",
            "http://localhost:8080/a@b",
            "http://[::1]:8080/a@b",
            "https://example.org/?mail=a:b@c",
            "curl http://localhost:8080 anna@nas",
            "curl 'http://localhost:x' 'anna@nas'",
            "network:///",
            "anna:secret@nas",
        ] {
            let mut packer = packer();
            assert_eq!(packer.string(address), address);
            assert_eq!(packer.passwords, 0);
        }
    }

    #[test]
    fn a_snapshot_keeps_the_password() {
        let mut packer = Packer::new(ANNA, RUN_ANNA, false);
        assert_eq!(
            packer.string("smb://anna:secret@nas/"),
            "smb://anna:secret@nas/"
        );
    }

    #[test]
    fn only_strings_change_and_comments_go() {
        let text = r##"(
    path: Some("/home/anna/a"), // of /home/anna
    /* two /* nested */ "/home/anna" */ quote: '"', slash: '\'', tick: ''',
    raw: r"/home/anna/b", hashed: r#"/home/anna/"c""#, bytes: b"/home/anna", raw_bytes: br"/home/anna",
    r#type: 5, bar: "untouched \u{444}", { "/home/anna": -1.5 },
)"##;
        let packed = packer().text(text, true).unwrap();
        assert_eq!(
            packed,
            r##"(
    path: Some("{wmde:home}/a"), 
      quote: '"', slash: '\'', tick: ''',
    raw: "{wmde:home}/b", hashed: "{wmde:home}/\"c\"", bytes: b"/home/anna", raw_bytes: br"/home/anna",
    r#type: 5, bar: "untouched \u{444}", { "{wmde:home}": -1.5 },
)"##
        );
    }

    #[test]
    fn what_does_not_end_is_refused() {
        for text in ["\"abc", "r#\"abc\"", "'", "/* abc", "b\"abc", "\"abc\\\""] {
            assert_eq!(
                packer().text(text, true),
                Err(TextError::Unclosed),
                "{text}"
            );
        }
        assert_eq!(packer().text("\"\\q\"", true), Err(TextError::BadString));
    }
}
