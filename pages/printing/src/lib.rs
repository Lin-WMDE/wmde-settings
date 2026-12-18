// SPDX-License-Identifier: GPL-3.0-only

//! CUPS for WMDE Settings.
//!
//! The page reads printers and jobs and prints its test page over IPP on cupsd's local socket,
//! as the user. Whatever needs an administrator - adding, removing, defaults, pausing, other
//! users' jobs, the device scan - goes through the root helper `wmde-print-helper`, started
//! by pkexec, which runs the CUPS tools with checked arguments.

pub mod admin;
pub mod cups;
pub mod ipp;
