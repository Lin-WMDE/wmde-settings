// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: running the printers' root helper through pkexec.

use std::path::Path;

use wmde_printing::admin::HELPER_PATH;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The password dialog was dismissed.
    Cancelled,
    /// polkit refused.
    NotAuthorized,
    /// The helper is missing or a CUPS tool failed; the details are in the journal.
    Failed,
}

/// Runs one helper command; returns what it printed.
pub async fn run(args: Vec<String>) -> Result<String, Failure> {
    // pkexec answers 127 for a missing program as for a refusal; say which it is.
    if !Path::new(HELPER_PATH).exists() {
        tracing::error!(path = HELPER_PATH, "the printers helper is not installed");
        return Err(Failure::Failed);
    }

    let output = tokio::process::Command::new("pkexec")
        .arg(HELPER_PATH)
        .args(&args)
        .output()
        .await
        .map_err(|why| {
            tracing::error!(%why, "cannot run pkexec");
            Failure::Failed
        })?;

    match output.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        // pkexec: 126 is a dismissed dialog, 127 a refusal.
        Some(126) => Err(Failure::Cancelled),
        Some(127) => Err(Failure::NotAuthorized),
        _ => {
            tracing::error!(
                command = args.first().map(String::as_str).unwrap_or_default(),
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                "the printers helper failed"
            );
            Err(Failure::Failed)
        }
    }
}
