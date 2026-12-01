// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The hardware media pipeline: rk-vicap video capture + KMPP encoders
//! ([`video`]), ALSA capture + Opus encode ([`audio`]), and the shared
//! auto-bitrate controller ([`auto_bitrate`]). The capture/encode halves
//! sit behind the `device` cargo feature (see the seams in `video/mod.rs`
//! and `audio.rs`); the controller is always compiled.

pub mod audio;
pub mod auto_bitrate;
#[cfg(any(feature = "device", test))]
mod i2s_repair;
pub mod video;
