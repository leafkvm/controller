// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! On-device GUI session and GUI-only operations.
//!
//! The on-device GUI registers on `/api/ws?local=1` over the private control
//! socket (one session at a time; newer replaces older). Events go directly
//! to the registered session, bypassing the broadcast bus.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use leafkvm_common::proto;
use prost::Message as _;
use tokio::sync::mpsc;

/// Outgoing frame channel of the registered GUI session, if connected.
static GUI: Mutex<Option<mpsc::Sender<Vec<u8>>>> = Mutex::new(None);

/// Registration of the local GUI session; dropping it (the session ended)
/// unregisters, unless a newer session has already replaced it.
pub struct GuiSession {
    tx: mpsc::Sender<Vec<u8>>,
}

/// Install `tx` as the local GUI session. A pending manual-auth request
/// belonged to the replaced session's dialog and fails over to 503.
pub fn register(tx: mpsc::Sender<Vec<u8>>) -> GuiSession {
    let replaced = GUI.lock().unwrap().replace(tx.clone());
    if replaced.is_some() {
        tracing::warn!("local GUI session replaced by a new connection");
    }
    crate::auth::manual_auth::fail_pending();
    GuiSession { tx }
}

impl Drop for GuiSession {
    fn drop(&mut self) {
        let mut gui = GUI.lock().unwrap();
        if gui.as_ref().is_some_and(|g| g.same_channel(&self.tx)) {
            *gui = None;
            drop(gui);
            crate::auth::manual_auth::fail_pending();
        }
    }
}

/// Advisory only: the GUI session may disconnect before a follow-up send.
pub fn connected() -> bool {
    GUI.lock().unwrap().is_some()
}

/// Send a GUI-only event, bypassing the broadcast bus. Returns false if no GUI
/// session is connected.
pub fn send(event: proto::event::Event) -> bool {
    let Some(gui) = GUI.lock().unwrap().clone() else {
        return false;
    };
    send_event(&gui, event);
    true
}

/// Best-effort frame straight to the GUI session, off the broadcast bus.
fn send_event(gui: &mpsc::Sender<Vec<u8>>, event: proto::event::Event) {
    let msg = proto::ServerMessage {
        msg: Some(proto::server_message::Msg::Event(proto::Event {
            event: Some(event),
        })),
    };
    if let Err(e) = gui.try_send(msg.encode_to_vec()) {
        tracing::warn!("event not delivered to GUI: {e}");
    }
}

// ---- GUI screenshot ----------------------------------------------------------

/// Scratch files for [`screenshot`]: next to the control socket, on
/// tmpfs, outside the file store.
const GUI_SCREENSHOT_DIR: &str = "/run/leafkvm";
/// How long the GUI gets to render and write. It renders on the next
/// loop pass and the panel is small, so this is pure slack.
const GUI_SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(2);
const GUI_SCREENSHOT_POLL: Duration = Duration::from_millis(20);

static GUI_SCREENSHOT_SEQ: AtomicU32 = AtomicU32::new(1);

pub enum ScreenshotError {
    NoGui,
    Failed(color_eyre::Report),
}

/// Hand the GUI a fresh scratch path, wait for the PNG to appear there
/// (the GUI renames it into place once complete), read it and delete it.
/// The GUI reports no failure back: a write that never lands is a
/// timeout, and the GUI's log has the reason.
pub async fn screenshot() -> Result<Vec<u8>, ScreenshotError> {
    let fail = |e: color_eyre::Report| ScreenshotError::Failed(e);
    tokio::fs::create_dir_all(GUI_SCREENSHOT_DIR)
        .await
        .map_err(|e| fail(e.into()))?;
    let seq = GUI_SCREENSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::path::Path::new(GUI_SCREENSHOT_DIR).join(format!("gui-screenshot-{seq}.png"));
    let event = proto::event::Event::GuiScreenshotRequested(proto::GuiScreenshotRequested {
        path: path.to_string_lossy().into_owned(),
    });
    if !send(event) {
        return Err(ScreenshotError::NoGui);
    }
    let deadline = tokio::time::Instant::now() + GUI_SCREENSHOT_TIMEOUT;
    loop {
        match tokio::fs::read(&path).await {
            Ok(png) => {
                let _ = tokio::fs::remove_file(&path).await;
                return Ok(png);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(fail(e.into())),
        }
        if tokio::time::Instant::now() >= deadline {
            // A write landing after this leaks one file to tmpfs until
            // reboot; rare enough not to track.
            return Err(fail(color_eyre::eyre::eyre!(
                "the GUI wrote no screenshot within {GUI_SCREENSHOT_TIMEOUT:?}"
            )));
        }
        tokio::time::sleep(GUI_SCREENSHOT_POLL).await;
    }
}
