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

/// Adds or removes the `allow` line of one bridge. Asks for no password when the file needs no
/// change; a file the user cannot read is left to the helper.
pub async fn set(bridge: &str, allow: bool) -> Result<(), Failure> {
    if wmde_bridge_acl::access(&[bridge])
        .is_ok_and(|access| access.iter().all(|access| !access.needs_edit(allow)))
    {
        return Ok(());
    }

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
