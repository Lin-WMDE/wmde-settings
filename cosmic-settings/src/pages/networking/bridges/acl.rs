// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: changing QEMU's bridge ACL through the root helper.

use std::path::Path;

use wmde_bridge_acl::HELPER_PATH;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The password dialog was dismissed.
    Cancelled,
    /// polkit refused.
    NotAuthorized,
    /// The helper is missing or failed; the details are in the journal.
    Failed,
}

/// Adds or removes the `allow` line of one bridge.
pub async fn set(bridge: &str, allow: bool) -> Result<(), Failure> {
    // pkexec answers 127 for a missing program as for a refusal; say which it is.
    if !Path::new(HELPER_PATH).exists() {
        tracing::error!(path = HELPER_PATH, "the bridge ACL helper is not installed");
        return Err(Failure::Failed);
    }

    let command = if allow {
        "allow-bridge"
    } else {
        "revoke-bridge"
    };
    let output = tokio::process::Command::new("pkexec")
        .arg(HELPER_PATH)
        .arg(command)
        .arg(bridge)
        .output()
        .await
        .map_err(|why| {
            tracing::error!(%why, "cannot run pkexec");
            Failure::Failed
        })?;

    match output.status.code() {
        Some(0) => Ok(()),
        // pkexec: 126 is a dismissed dialog, 127 a refusal.
        Some(126) => Err(Failure::Cancelled),
        Some(127) => Err(Failure::NotAuthorized),
        _ => {
            tracing::error!(
                status = %output.status,
                stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                "the bridge ACL helper failed"
            );
            Err(Failure::Failed)
        }
    }
}
