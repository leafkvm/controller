// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::future::poll_fn;
use std::io;
use std::task::{ready, Context, Poll};

use tokio::io::unix::AsyncFd;

use crate::{
    codes::{EV_SW, EV_SYN, SYN_REPORT},
    Device, ReadEvent,
};

pub struct AsyncDevice {
    fd: AsyncFd<Device>,
}

impl AsyncDevice {
    pub fn new(device: Device) -> io::Result<Self> {
        Ok(Self {
            fd: AsyncFd::new(device)?,
        })
    }
    pub fn device(&self) -> &Device {
        self.fd.get_ref()
    }

    /// Successful reads retain readiness: libevdev may still buffer events even
    /// after its kernel fd becomes empty. Clear only when read_event WouldBlocks.
    pub fn poll_next_event(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<ReadEvent>> {
        loop {
            let mut guard = ready!(self.fd.poll_read_ready_mut(cx))?;
            match guard.try_io(|fd| fd.get_mut().read_event()) {
                Ok(result) => return Poll::Ready(result),
                Err(_) => continue,
            }
        }
    }

    pub async fn next_event(&mut self) -> io::Result<ReadEvent> {
        poll_fn(|cx| self.poll_next_event(cx)).await
    }
}

/// Initial switch state, then changes. Keep the last valid state throughout
/// recovery and emit the repaired value only after SyncFinished. In particular,
/// lost events never invent a temporary false value for power/video switches.
pub struct SwitchStream {
    input: AsyncDevice,
    code: u16,
    state: Option<bool>,
}

impl SwitchStream {
    pub fn new(device: Device, code: u16) -> io::Result<Self> {
        if !device.has_event(EV_SW, code) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "input switch not supported",
            ));
        }
        Ok(Self {
            input: AsyncDevice::new(device)?,
            code,
            state: None,
        })
    }

    /// Cancellation-safe; both libevdev recovery progress and the last published
    /// value are retained in self if another select! branch wins.
    pub async fn next_state(&mut self) -> io::Result<bool> {
        if self.state.is_none() {
            let value = self.input.device().event_value(EV_SW, self.code) != 0;
            self.state = Some(value);
            return Ok(value);
        }
        loop {
            let value = match self.input.next_event().await? {
                ReadEvent::SyncStarted => continue,
                ReadEvent::SyncFinished => self.input.device().event_value(EV_SW, self.code) != 0,
                ReadEvent::Event(event) if event.kind == EV_SYN && event.code == SYN_REPORT => {
                    self.input.device().event_value(EV_SW, self.code) != 0
                }
                _ => continue,
            };
            if self.state != Some(value) {
                self.state = Some(value);
                return Ok(value);
            }
        }
    }
}
