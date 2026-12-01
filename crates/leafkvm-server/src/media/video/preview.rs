// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Raw-frame preview for the on-device GUI: a capture consumer that passes
//! each frame's DMA-BUF over a unix datagram socket (`set_video_socket`).
//!
//! Delivery is best-effort and non-blocking: a slow compositor gets frames
//! dropped, never a stalled capture loop. The consumer detaches itself when
//! the preview is switched off and is re-attached on the next enable.

use std::os::fd::AsRawFd as _;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use color_eyre::eyre;
use leafkvm_common::video_socket::{try_send_video_frame, VideoFrameInfo};
use tracing::{info, warn};

use crate::media::video::source::{self, Frame, FrameConsumer, SourceParams, Verdict};

/// Where preview frames should go; None = preview off.
static WANTED_PATH: Mutex<Option<String>> = Mutex::new(None);
/// A PreviewConsumer is attached (set/cleared under WANTED_PATH's lock).
static ATTACHED: AtomicBool = AtomicBool::new(false);

pub fn set_socket(path: Option<String>) -> eyre::Result<()> {
    let mut wanted = WANTED_PATH.lock().unwrap();
    info!("preview socket: {:?} -> {:?}", *wanted, path);
    *wanted = path;
    if wanted.is_some() && !ATTACHED.swap(true, Ordering::Relaxed) {
        if let Err(e) = source::attach(Box::new(PreviewConsumer {
            socket: None,
            connected: None,
        })) {
            ATTACHED.store(false, Ordering::Relaxed);
            return Err(e);
        }
    }
    Ok(())
}

struct PreviewConsumer {
    socket: Option<UnixDatagram>,
    connected: Option<String>,
}

impl PreviewConsumer {
    /// Detach bookkeeping: allow a future set_socket to re-attach. Must run
    /// under the WANTED_PATH lock so enable-vs-detach races serialize.
    fn detach(&self) -> Verdict {
        ATTACHED.store(false, Ordering::Relaxed);
        Verdict::Detach
    }
}

impl FrameConsumer for PreviewConsumer {
    fn label(&self) -> &'static str {
        "preview"
    }

    fn start(&mut self, _params: &SourceParams) -> eyre::Result<()> {
        Ok(())
    }

    fn frame(&mut self, params: &SourceParams, frame: &Frame<'_>) -> Verdict {
        let mut wanted = WANTED_PATH.lock().unwrap();
        let Some(path) = wanted.clone() else {
            return self.detach();
        };

        if self.connected.as_deref() != Some(&path) {
            match connect(&path) {
                Ok(socket) => {
                    self.socket = Some(socket);
                    self.connected = Some(path.clone());
                }
                Err(e) => {
                    warn!("preview socket connect {path:?} failed: {e}");
                    // The GUI's socket is gone; forget the path so the GUI
                    // has to set it again rather than us retrying forever.
                    *wanted = None;
                    return self.detach();
                }
            }
        }

        let info = VideoFrameInfo {
            width: params.width,
            height: params.height,
            format: params.format,
            stride: params.stride,
            buffer_len: frame.len as u64,
            frame_ts: frame.ts_us,
            sent_ts: std::time::SystemTime::now(),
            color: params.color,
        };
        match try_send_video_frame(self.socket.as_ref().unwrap(), &info, frame.fd.as_raw_fd()) {
            Ok(_sent) => Verdict::Continue, // false = receiver full, frame dropped
            Err(e) => {
                warn!("preview send failed (disabling preview): {e}");
                *wanted = None;
                self.detach()
            }
        }
    }
}

fn connect(path: &str) -> std::io::Result<UnixDatagram> {
    let socket = UnixDatagram::unbound()?;
    socket.connect(path)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}
