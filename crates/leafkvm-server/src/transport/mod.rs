// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! How bytes reach [`crate::dispatch`]: the HTTP/WebSocket server (also
//! bound on the local control socket), the WebRTC peer connections, and
//! the realtime WebSocket media plane. Transports authenticate, frame and
//! bridge — business logic lives in the subsystems they call.

pub mod channel;
mod frontend;
pub mod http;
pub mod moonlight;
pub mod realtime;
pub mod session;
pub mod webrtc;
pub mod ws_bwe;
