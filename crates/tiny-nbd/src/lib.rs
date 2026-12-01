// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Attach a userspace-backed virtual block device through the Linux NBD
//! (network block device) driver.
//!
//! [`NbdSession::start`] binds one end of a socketpair to an `/dev/nbdX`
//! device via the ioctls in [`kernel`] and serves the NBD transmission
//! protocol on the other end out of a [`BlockBackend`]. The data source
//! itself — a file, an HTTP remote, whatever — is the caller's code;
//! this crate only drives the kernel and speaks the protocol.

pub mod kernel;
mod session;

pub use session::{BlockBackend, Error, NbdOptions, NbdSession, Result};

use bitflags::bitflags;

bitflags! {
  /// Transmission flags reported to the kernel with `NBD_SET_FLAGS`.
  #[derive(Copy, Clone, Debug)]
  pub struct TransmitFlags: u16 {
    const HAS_FLAGS = 1 << 0;
    const READ_ONLY = 1 << 1;
    const SEND_FLUSH = 1 << 2;
    const SEND_FUA = 1 << 3;
    const ROTATIONAL = 1 << 4;
    const SEND_TRIM = 1 << 5;
    const SEND_WRITE_ZEROES = 1 << 6;
    const SEND_DF = 1 << 7;
    const CAN_MULTI_CONN = 1 << 8;
    const SEND_RESIZE = 1 << 9;
    const SEND_CACHE = 1 << 10;
    const SEND_FAST_ZERO = 1 << 11;
  }
}
