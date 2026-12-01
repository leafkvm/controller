// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Settings shared by the local GUI and DRM display backend.

use crate::Rotation;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub struct DisplaySettings {
    pub max_brightness: i32, // max 255
    pub dim_after: i32,      // in seconds
    pub off_after: i32,      // in seconds, 0 means do not turn off
    pub rotate: Rotation,
    pub wake_on_activity: bool,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        DisplaySettings {
            max_brightness: 255,
            dim_after: 120,
            off_after: 0,
            rotate: Rotation::R270,
            wake_on_activity: true,
        }
    }
}
