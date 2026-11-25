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
//! `apply` checks the request and hands the work to the transient unit `wmde-pkg-apply`,
//! which runs the internal verb `transact`. pacman therefore does not die with Settings:
//! closing the window (or Settings crashing) mid-commit would otherwise send it
//! SIGPIPE/SIGHUP halfway through unpacking. `systemd-inhibit` keeps the machine from
//! shutting down or sleeping meanwhile.
//!
//! The unit writes its output to `/run/wmde/apply.log` and, last, `/run/wmde/apply.result`
//! (`exit=`, `after=`), so a page opened later can tell how it ended: `--collect` unloads
//! the unit, and its exit status with it. The system update uses the same layout under its
//! own verb, `upgrade`.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, ExitCode};
use wmde_optional_components::{
    APPLY, Component, DB_LOCK, Finished, LOCAL_DB, Plan, RUN_DIR, SYSTEM_DIR, UNIT_PREFIX,
    after_of, exit, installed_names, langpack_candidates, languages, load, lock_path, log_path,
    nvidia_lib32, result_path, unit,
};

const USAGE: &str = "usage: wmde-pkg-helper apply [--remove ID...] [--install ID...]";

/// Lines of the log `apply` prints when the transaction fails.
const TAIL_LINES: usize = 30;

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

/// pacman's lock, or any `wmde-pkg-*` unit that is starting, running or stopping. The
/// units count even before pacman takes the lock (the update takes a snapshot first).
fn busy() -> bool {
    if Path::new(DB_LOCK).exists() {
        return true;
    }
    Command::new("systemctl")
        .args([
            "list-units",
            "--type=service",
            "--state=activating,active,deactivating",
            "--no-legend",
            "--plain",
        ])
        .arg(format!("{UNIT_PREFIX}*"))
        .output()
        .is_ok_and(|output| !output.stdout.trim_ascii().is_empty())
}

/// `/run/wmde` (0755) and its exclusive lock, taken without waiting. `None` when another
/// request holds it. The lock lasts as long as the returned file.
fn take_lock() -> std::io::Result<Option<fs::File>> {
    fs::create_dir_all(RUN_DIR)?;
    fs::set_permissions(RUN_DIR, fs::Permissions::from_mode(0o755))?;

    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(lock_path())?;
    // SAFETY: the descriptor belongs to `file`, which outlives the call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(err)
    }
}

/// An empty `apply.log` (0644) and no stale `apply.result`. Only under the lock.
fn prepare_run_dir() -> std::io::Result<()> {
    let log = log_path(APPLY);
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(&log)?;
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644))?;

    match fs::remove_file(result_path(APPLY)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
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

    // The lock first, then the checks: between two requests only one gets this far.
    let _lock = match take_lock() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            say("wmde-pkg-helper: another request is being applied");
            return exit::BUSY;
        }
        Err(err) => {
            say(&format!(
                "wmde-pkg-helper: {}: {err}",
                lock_path().display()
            ));
            return exit::FAILED;
        }
    };
    if busy() {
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
    if let Err(err) = prepare_run_dir() {
        say(&format!("wmde-pkg-helper: {RUN_DIR}: {err}"));
        return exit::FAILED;
    }

    plan.uid = Some(uid);
    let log = log_path(APPLY);

    let status = Command::new("systemd-run")
        .arg(format!("--unit={}", unit(APPLY)))
        .args([
            "--description=WMDE optional components",
            "--collect",
            "--wait",
            "--quiet",
            "--service-type=exec",
        ])
        // stderr inherits stdout: both land in the log, in order.
        .arg(format!(
            "--property=StandardOutput=append:{}",
            log.display()
        ))
        .args([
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

    if let Err(err) = status {
        say(&format!("wmde-pkg-helper: systemd-run: {err}"));
        return exit::FAILED;
    }

    // The result file is the record; a unit that died before writing it failed.
    let code = fs::read_to_string(result_path(APPLY))
        .ok()
        .and_then(|text| Finished::parse(&text))
        .map_or(exit::FAILED, |finished| finished.exit);

    if code != exit::OK {
        print_log_tail();
    }
    code
}

/// The last lines of the log, for Settings to show when something went wrong.
fn print_log_tail() {
    let Ok(text) = fs::read_to_string(log_path(APPLY)) else {
        return;
    };
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let _ = writeln!(std::io::stdout(), "{tail}");
}

/// Runs inside `wmde-pkg-apply`, as root: do the work, then record how it ended.
fn transact(args: &[String]) -> u8 {
    if !is_root() || std::env::var_os("INVOCATION_ID").is_none() {
        say("wmde-pkg-helper: transact runs only inside its systemd unit");
        return exit::USAGE;
    }

    let (code, after) = run(args);

    // Atomic: a reader sees either no result or a whole one.
    let finished = Finished { exit: code, after };
    let path = result_path(APPLY);
    let partial = path.with_extension("result.tmp");
    let written = fs::write(&partial, finished.to_text())
        .and_then(|()| fs::set_permissions(&partial, fs::Permissions::from_mode(0o644)))
        .and_then(|()| fs::rename(&partial, &path));
    if let Err(err) = written {
        say(&format!("wmde-pkg-helper: {}: {err}", path.display()));
    }

    code
}

/// Remove, then install, then groups. Returns the exit code and what the user has to do
/// afterwards.
fn run(args: &[String]) -> (u8, Option<wmde_optional_components::After>) {
    let plan = match Plan::parse(args, true) {
        Ok(plan) => plan,
        Err(err) => {
            say(&format!("wmde-pkg-helper: {err}"));
            return (exit::USAGE, None);
        }
    };
    let components = match components(&plan) {
        Ok(components) => components,
        Err(err) => {
            say(&format!("wmde-pkg-helper: {err}"));
            return (exit::USAGE, None);
        }
    };
    let find = |id: &String| components.iter().find(|c| &c.id == id);

    let installed = match installed_names(Path::new(LOCAL_DB)) {
        Ok(installed) => installed,
        Err(err) => {
            say(&format!("wmde-pkg-helper: {LOCAL_DB}: {err}"));
            return (exit::FAILED, None);
        }
    };
    let languages = languages(&fs::read_to_string("/etc/locale.conf").unwrap_or_default());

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
        return (exit::FAILED, None);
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
    // -Syu with the targets, the only way Arch supports: a bare -S takes package versions
    // from the database of the last upgrade, which the mirrors may no longer have (404).
    // Settings refuses to install while updates are pending, so the upgrade part is empty
    // unless one landed in between, and then it goes in whole rather than partly.
    if !install.is_empty()
        && !pacman(
            &["-Syu", "--needed", "--noconfirm", "--noprogressbar"],
            &install,
        )
    {
        return (exit::FAILED, None);
    }

    if !groups.is_empty() {
        let Some(user) = plan.uid.and_then(user_name) else {
            say("wmde-pkg-helper: cannot resolve the user who asked");
            return (exit::FAILED, None);
        };
        for group in &groups {
            let added = Command::new("gpasswd")
                .args(["-a", &user, group])
                .status()
                .is_ok_and(|status| status.success());
            if !added {
                say(&format!("wmde-pkg-helper: could not add {user} to {group}"));
                return (exit::FAILED, None);
            }
        }
    }

    // -Syu may have upgraded the kernel, mesa or the stack on the way. wmde-desktop's pacman
    // hook lists what needs a restart in /run/wmde/reboot-required; it stays until a reboot,
    // so it also carries an earlier upgrade the user has not rebooted after.
    let reboot_pending =
        fs::metadata(Path::new(RUN_DIR).join("reboot-required")).is_ok_and(|meta| meta.len() > 0);
    let after = after_of(
        plan.install
            .iter()
            .filter_map(find)
            .filter_map(|component| component.after)
            .chain(reboot_pending.then_some(wmde_optional_components::After::Reboot)),
    );
    (exit::OK, after)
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
