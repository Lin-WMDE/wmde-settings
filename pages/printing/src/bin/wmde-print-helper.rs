// SPDX-License-Identifier: GPL-3.0-only

//! Root helper of WMDE Settings for printers. pkexec starts it with one command; the commands
//! are listed in `wmde_printing::admin`. Each runs a CUPS tool from `/usr/bin` with checked
//! arguments, in the C locale and an empty environment, and passes its error on.

use std::io::Write;
use std::process::{Command, ExitCode, Stdio};

use wmde_printing::admin::{
    Device, configure_pair, exit, parse_devices, valid_model, valid_printer_name, valid_uri,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    match args.as_slice() {
        ["add", name, uri, model]
            if valid_printer_name(name) && valid_uri(uri) && valid_model(model) =>
        {
            run("lpadmin", &["-p", name, "-E", "-v", uri, "-m", model])
        }
        ["delete", name] if valid_printer_name(name) => run("lpadmin", &["-x", name]),
        ["default", name] if valid_printer_name(name) => run("lpadmin", &["-d", name]),
        ["pause", name] if valid_printer_name(name) => run("cupsdisable", &[name]),
        ["resume", name] if valid_printer_name(name) => {
            let enabled = run("cupsenable", &[name]);
            if enabled != ExitCode::SUCCESS {
                return enabled;
            }
            run("cupsaccept", &[name])
        }
        ["configure", name, pairs @ ..] if valid_printer_name(name) && !pairs.is_empty() => {
            configure(name, pairs)
        }
        ["cancel-all", name] if valid_printer_name(name) => run("cancel", &["-a", name]),
        ["cancel", job] if job.parse::<u32>().is_ok() => run("cancel", &[job]),
        ["devices"] => devices(),
        _ => {
            eprintln!(
                "usage: wmde-print-helper add NAME URI MODEL | delete|default|pause|resume|cancel-all NAME\n\
                 \x20      | configure NAME KEY=VALUE... | cancel JOB | devices"
            );
            ExitCode::from(exit::USAGE)
        }
    }
}

fn configure(name: &str, pairs: &[&str]) -> ExitCode {
    let mut args: Vec<String> = vec!["-p".into(), name.into()];
    for pair in pairs {
        let Some((key, value)) = configure_pair(pair) else {
            eprintln!("wmde-print-helper: '{pair}' is not a setting it changes");
            return ExitCode::from(exit::USAGE);
        };
        match key {
            "info" => args.extend(["-D".into(), value.into()]),
            "location" => args.extend(["-L".into(), value.into()]),
            key => args.extend(["-o".into(), format!("{key}-default={value}")]),
        }
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run("lpadmin", &args)
}

fn devices() -> ExitCode {
    let output = match tool("lpinfo")
        .args(["-l", "-v", "--timeout", "10"])
        .stderr(Stdio::inherit())
        .output()
    {
        Ok(output) => output,
        Err(why) => {
            eprintln!("wmde-print-helper: cannot run lpinfo: {why}");
            return ExitCode::from(exit::FAILED);
        }
    };
    if !output.status.success() {
        return ExitCode::from(exit::FAILED);
    }

    let mut stdout = std::io::stdout().lock();
    for device in parse_devices(&String::from_utf8_lossy(&output.stdout)) {
        // A closed pipe leaves nothing to report to.
        let _ = writeln!(stdout, "{}", Device::to_line(&device));
    }
    ExitCode::SUCCESS
}

fn tool(name: &str) -> Command {
    let mut command = Command::new(format!("/usr/bin/{name}"));
    command
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin")
        .stdin(Stdio::null());
    command
}

fn run(name: &str, args: &[&str]) -> ExitCode {
    match tool(name).args(args).status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("wmde-print-helper: {name} failed: {status}");
            ExitCode::from(exit::FAILED)
        }
        Err(why) => {
            eprintln!("wmde-print-helper: cannot run {name}: {why}");
            ExitCode::from(exit::FAILED)
        }
    }
}
