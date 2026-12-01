// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers used across multiple subsystems (resumable HTTP
//! downloads, evdev switches).

pub mod download;
#[cfg(feature = "device")]
pub mod evdev_switch;
