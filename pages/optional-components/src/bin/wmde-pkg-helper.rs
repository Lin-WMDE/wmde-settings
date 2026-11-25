// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: the one root helper for pacman, started by Settings through pkexec.
//!
//! ```text
//! pkexec /usr/lib/wmde/wmde-pkg-helper apply [--remove ID...] [--install ID...]
//! ```
//!
//! IDs are optional components (`wmde-component-<id>`) described in
//! `/usr/share/wmde/optional-components/`. Nothing the caller passes ever reaches pacman as
//! an option: the helper builds every pacman command line itself.
//!
//! `apply` checks the request and hands the work to a transient systemd unit running the
//! internal verb `transact`. pacman therefore does not die with Settings: closing the window
//! (or Settings crashing) mid-commit would otherwise send it SIGPIPE/SIGHUP halfway through
//! unpacking. `systemd-inhibit` keeps the machine from shutting down or sleeping meanwhile.
//! The output goes to the journal of the unit; `apply` prints its tail when the transaction
//! fails.
//!
//! The system update session adds `upgrade` here as one more verb.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitCode};
use wmde_optional_components::{
    Component, DB_LOCK, LOCAL_DB, Plan, SYSTEM_DIR, UNIT, exit, installed_names,
    langpack_candidates, languages, load, nvidia_lib32,
};

const USAGE: &str = "usage: wmde-pkg-helper apply [--remove ID...] [--install ID...]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let code = match args.first().map(String::as_str) {
        Some("apply") => apply(&args[1..]),
        Some("transact") => transact(&args[1..]),
        _ => {
            say(USAGE);
            exit::USAGE
        }
    };

    ExitCode::from(code)
}

/// Write a line to stderr. Settings may be gone by the time the helper speaks, and a
/// failed write must not abort the helper (`eprintln!` would panic).
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Load every component the plan names, from the system directory only.
fn components(plan: &Plan) -> Result<Vec<Component>, String> {
    plan.remove
        .iter()
        .chain(&plan.install)
        .map(|id| load(Path::new(SYSTEM_DIR), id).map_err(|err| format!("{id}: {err}")))
        .collect()
}

/// Entry point for pkexec: check, then run the transaction in its own unit and wait.
fn apply(args: &[String]) -> u8 {
    if !is_root() {
        say("wmde-pkg-helper: must run as root, through pkexec");
        return exit::USAGE;
    }
    let Some(uid) = std::env::var("PKEXEC_UID")
        .ok()
        .and_then(|uid| uid.parse::<u32>().ok())
    else {
        say("wmde-pkg-helper: not started through pkexec (PKEXEC_UID is not set)");
        return exit::USAGE;
    };

    let mut plan = match Plan::parse(args, false) {
        Ok(plan) => plan,
        Err(err) => {
            say(&format!("wmde-pkg-helper: {err}\n{USAGE}"));
            return exit::USAGE;
        }
    };
    if let Err(err) = components(&plan) {
        say(&format!("wmde-pkg-helper: {err}"));
        return exit::USAGE;
    }

    if Path::new(DB_LOCK).exists() || unit_active() {
        say("wmde-pkg-helper: the package database is in use by another program");
        return exit::BUSY;
    }

    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(err) => {
            say(&format!("wmde-pkg-helper: cannot find itself: {err}"));
            return exit::FAILED;
        }
    };

    plan.uid = Some(uid);
    let since = format!(
        "@{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );

    let status = Command::new("systemd-run")
        .args([
            "--unit",
            UNIT,
            "--description=WMDE optional components",
            "--collect",
            "--wait",
            "--quiet",
            "--service-type=exec",
            "--",
            "/usr/bin/systemd-inhibit",
            "--what=shutdown:sleep",
            "--who=WMDE",
            "--why=Installing or removing optional components",
            "--mode=block",
        ])
        .arg(&exe)
        .arg("transact")
        .args(plan.to_args())
        .status();

    let code = match status {
        Ok(status) => match status.code() {
            Some(0) => exit::OK,
            Some(code) => u8::try_from(code)
                .ok()
                .filter(|code| (exit::BUSY..=exit::FAILED).contains(code))
                .unwrap_or(exit::FAILED),
            _ => exit::FAILED,
        },
        Err(err) => {
            say(&format!("wmde-pkg-helper: systemd-run: {err}"));
            return exit::FAILED;
        }
    };

    if code != exit::OK {
        print_journal_tail(&since);
    }
    code
}

fn unit_active() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", &format!("{UNIT}.service")])
        .status()
        .is_ok_and(|status| status.success())
}

/// The last lines pacman wrote, for Settings to show when something went wrong.
fn print_journal_tail(since: &str) {
    let Ok(output) = Command::new("journalctl")
        .args(["--unit", &format!("{UNIT}.service"), "--since", since])
        .args(["--output=cat", "--no-pager", "--lines=30"])
        .output()
    else {
        return;
    };
    let _ = std::io::stdout().write_all(&output.stdout);
}

/// Runs inside the transient unit, as root: remove, then install, then groups.
fn transact(args: &[String]) -> u8 {
    if !is_root() || std::env::var_os("INVOCATION_ID").is_none() {
        say("wmde-pkg-helper: transact runs only inside its systemd unit");
        return exit::USAGE;
    }

    let plan = match Plan::parse(args, true) {
        Ok(plan) => plan,
        Err(err) => {
            say(&format!("wmde-pkg-helper: {err}"));
            return exit::USAGE;
        }
    };
    let components = match components(&plan) {
        Ok(components) => components,
        Err(err) => {
            say(&format!("wmde-pkg-helper: {err}"));
            return exit::USAGE;
        }
    };
    let find = |id: &String| components.iter().find(|c| &c.id == id);

    let installed = match installed_names(Path::new(LOCAL_DB)) {
        Ok(installed) => installed,
        Err(err) => {
            say(&format!("wmde-pkg-helper: {LOCAL_DB}: {err}"));
            return exit::FAILED;
        }
    };
    let languages = languages(&std::fs::read_to_string("/etc/locale.conf").unwrap_or_default());

    // Removal first: it never needs a fresh sync database, and a failed install then does
    // not leave a removal undone.
    let mut remove = Vec::new();
    for component in plan.remove.iter().filter_map(find) {
        if installed.contains(&component.package()) {
            remove.push(component.package());
        }
        if let Some(prefix) = &component.langpacks {
            remove.extend(
                languages
                    .iter()
                    .flat_map(|language| langpack_candidates(prefix, language))
                    .filter(|name| installed.contains(name)),
            );
        }
    }
    if !remove.is_empty() && !pacman(&["-Rs", "--noconfirm", "--noprogressbar"], &remove) {
        return exit::FAILED;
    }

    let mut install = Vec::new();
    let mut groups = BTreeSet::new();
    for component in plan.install.iter().filter_map(find) {
        install.push(component.package());
        if let Some(prefix) = &component.langpacks {
            install.extend(languages.iter().filter_map(|language| {
                langpack_candidates(prefix, language)
                    .into_iter()
                    .find(|name| in_sync_db(name))
            }));
        }
        if component.gpu_lib32 {
            install.extend(nvidia_lib32(&installed).iter().map(|&name| name.to_owned()));
        }
        groups.extend(component.groups.iter().cloned());
    }
    // No -y: a refresh without the matching upgrade is how partial upgrades happen.
    // Settings refuses to install while updates are pending.
    if !install.is_empty()
        && !pacman(
            &["-S", "--needed", "--noconfirm", "--noprogressbar"],
            &install,
        )
    {
        return exit::FAILED;
    }

    if !groups.is_empty() {
        let Some(user) = plan.uid.and_then(user_name) else {
            say("wmde-pkg-helper: cannot resolve the user who asked");
            return exit::FAILED;
        };
        for group in &groups {
            let added = Command::new("gpasswd")
                .args(["-a", &user, group])
                .status()
                .is_ok_and(|status| status.success());
            if !added {
                say(&format!("wmde-pkg-helper: could not add {user} to {group}"));
                return exit::FAILED;
            }
        }
    }

    exit::OK
}

/// Run pacman with fixed options and package names after `--`.
fn pacman(options: &[&str], packages: &[String]) -> bool {
    say(&format!(
        "pacman {} -- {}",
        options.join(" "),
        packages.join(" ")
    ));
    match Command::new("pacman")
        .args(options)
        .arg("--")
        .args(packages)
        .status()
    {
        Ok(status) if status.success() => true,
        Ok(status) => {
            say(&format!("wmde-pkg-helper: pacman exited with {status}"));
            false
        }
        Err(err) => {
            say(&format!("wmde-pkg-helper: pacman: {err}"));
            false
        }
    }
}

fn in_sync_db(name: &str) -> bool {
    Command::new("pacman")
        .args(["-Si", "--", name])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Login name for a uid, through NSS like every other tool would.
fn user_name(uid: u32) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 4096];
    // SAFETY: an all-zero passwd is a valid value for getpwuid_r to fill.
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    // SAFETY: every pointer refers to live, correctly sized storage owned by this frame.
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            &raw mut passwd,
            buffer.as_mut_ptr(),
            buffer.len(),
            &raw mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return None;
    }

    // SAFETY: on success pw_name points to a NUL-terminated string inside `buffer`.
    let name = unsafe { std::ffi::CStr::from_ptr(passwd.pw_name) };
    name.to_str().ok().map(str::to_owned)
}
