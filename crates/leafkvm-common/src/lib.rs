// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use serde::{Deserialize, Serialize};

pub mod display;
pub mod pixel_format;
pub mod utils;
#[cfg(feature = "sendfd")]
pub mod video_socket;

pub mod prod;
#[cfg(feature = "proto")]
pub mod proto;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[repr(u32)]
pub enum Rotation {
    R0,
    R90,
    R180,
    R270,
}

impl Rotation {
    pub fn rotate_w_h<T>(self, width: T, height: T) -> (T, T) {
        match self {
            Rotation::R0 => (width, height),
            Rotation::R90 => (height, width),
            Rotation::R180 => (width, height),
            Rotation::R270 => (height, width),
        }
    }

    pub fn rotate_x_y<T>(self, x: T, y: T, width: T, height: T) -> (T, T)
    where
        T: Copy + std::ops::Sub<Output = T>,
    {
        match self {
            Rotation::R0 => (x, y),
            Rotation::R90 => {
                // (320, 240) => (0, 320)
                (height - y, x)
            }
            Rotation::R180 => (width - x, height - y),
            Rotation::R270 => (y, width - x),
        }
    }

    pub fn rotate_dx_dy<T>(self, dx: T, dy: T) -> (T, T)
    where
        T: Copy + std::ops::Neg<Output = T>,
    {
        match self {
            Rotation::R0 => (dx, dy),
            Rotation::R90 => (-dy, dx),
            Rotation::R180 => (-dx, -dy),
            Rotation::R270 => (dy, -dx),
        }
    }
}

#[cfg(feature = "rk-rga")]
impl From<Rotation> for rk_rga::Rotation {
    fn from(value: Rotation) -> Self {
        match value {
            Rotation::R0 => Self::Rot0,
            Rotation::R90 => Self::Rot90,
            Rotation::R180 => Self::Rot180,
            Rotation::R270 => Self::Rot270,
        }
    }
}

/// Quantization (sample-value) range of a video source. Tells a consumer how
/// to scale luma/chroma back to display levels.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ColorRange {
    /// "MPEG" / studio / limited range (luma 16-235).
    Limited,
    /// "JPEG" / PC / full range (luma 0-255).
    Full,
}

/// Colorimetry — primaries + transfer function + matrix coefficients — of a
/// video source.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ColorSpace {
    /// Rec. 709 — the standard for HD content.
    Bt709,
    /// Rec. 601 625-line (PAL/SECAM SD).
    Bt601_625,
    /// Rec. 601 525-line (NTSC SD).
    Bt601_525,
    /// Rec. 2020 non-constant luminance (UHD / wide gamut).
    Bt2020Ncl,
}

/// Full colour signalling for one video source: quant range + colorimetry.
///
/// Shared across crates — produced by the capture side (the bridge report), carried with each
/// preview frame over the video socket, consumed by the encoder (→ H.264/H.265
/// VUI) and by the local preview compositor (→ CPU color conversion after scaling).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ColorInfo {
    pub range: ColorRange,
    pub space: ColorSpace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecialEvent {
    ScreenTouch,
    PhysicalButtonPressed(i32),
    PhysicalButtonReleased(i32),
    ForceScreenOn,
}

#[derive(PartialEq, Eq, Debug, Clone, Copy, Default)]
pub struct VideoPreviewConfig {
    /// from 0 to 255. 0 means fit to window; 255 means original size.
    pub scale_factor: u8,
    /// offset in pixels. (0, 0) means center-aligned. The unit of offset is pixels on the screen (rather than pixels in the source video frame).
    pub offset: (i16, i16),
    /// Whether to show the video preview
    pub show: bool,
}
