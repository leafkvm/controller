//! RustDesk IPC transport bridge:
//! - Main IPC client (`/tmp/RustDesk/ipc`) -> lazy `RustdeskStatus` property
//! - CM IPC server (`/tmp/RustDesk/ipc_cm`) -> `RustdeskCmEvent` / `RustdeskCmAction`
//! - External media & input `SOCK_SEQPACKET` server (`/tmp/leafkvm_rustdesk_socket`)
//!   -> `media::video`, `media::audio`, and `input::Source`

mod backend;
mod ipc;
mod keymap;
mod proto;

use leafkvm_common::proto::property::Prop;

use crate::properties::Registry;

pub use backend::run_backend;
pub use ipc::{cm_action, run_cm};

/// Register the lazy `RustdeskStatus` async property source.
pub fn init(registry: &mut Registry) {
    let number = Prop::RustdeskStatus(Default::default()).number();
    registry.register_async(number, || {
        Box::pin(async { Prop::RustdeskStatus(ipc::query_status().await) })
    });
}
