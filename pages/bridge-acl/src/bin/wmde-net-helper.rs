// SPDX-License-Identifier: GPL-3.0-only

//! Root helper of WMDE Settings for QEMU's bridge ACL. pkexec starts it with one command:
//!
//! ```text
//! wmde-net-helper allow-bridge NAME    add an `allow NAME` line to /etc/qemu/bridge.conf
//! wmde-net-helper revoke-bridge NAME   remove the `allow NAME` lines
//! ```
//!
//! It touches no other file and no other line, and never writes `all`. The file is replaced
//! whole: written next to itself with its owner and mode, then renamed over.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::ExitCode;

use wmde_bridge_acl::{ACL_FILE, exit, valid_name, with_allow, without_allow};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [command, name] = args.as_slice() else {
        return usage();
    };

    let edit = match command.as_str() {
        "allow-bridge" => with_allow,
        "revoke-bridge" => without_allow,
        _ => return usage(),
    };

    if !valid_name(name) {
        eprintln!("wmde-net-helper: '{name}' is not a bridge name");
        return ExitCode::from(exit::USAGE);
    }

    let path = Path::new(ACL_FILE);
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(why) if why.kind() == ErrorKind::NotFound => String::new(),
        Err(why) => {
            eprintln!("wmde-net-helper: cannot read {ACL_FILE}: {why}");
            return ExitCode::from(exit::IO);
        }
    };

    let Some(text) = edit(&text, name) else {
        return ExitCode::SUCCESS;
    };

    match replace(path, &text) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("wmde-net-helper: cannot write {ACL_FILE}: {why}");
            ExitCode::from(exit::IO)
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: wmde-net-helper allow-bridge|revoke-bridge NAME");
    ExitCode::from(exit::USAGE)
}

/// Replaces `path` with `text` in one rename, keeping the owner and mode of the file there.
/// A new file is root's, `0644`, in a `0755` directory.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    if !dir.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(dir)?;
    }

    let old = fs::metadata(path).ok();
    let mode = old
        .as_ref()
        .map_or(0o644, |meta| meta.permissions().mode() & 0o7777);

    let tmp = dir.join(format!(".bridge.conf.wmde-{}", std::process::id()));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(text.as_bytes())?;
        if let Some(old) = &old {
            use std::os::unix::fs::MetadataExt;
            std::os::unix::fs::fchown(&file, Some(old.uid()), Some(old.gid()))?;
        }
        // Set after the owner: the umask must not narrow it, and a chown may clear set-id bits.
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();

    if written.is_err() {
        // Nothing to keep: the old file is still in place.
        let _ = fs::remove_file(&tmp);
    }
    written?;

    File::open(dir)?.sync_all()
}
