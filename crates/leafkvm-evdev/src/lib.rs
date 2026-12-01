// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Owned libevdev devices, sysfs name discovery and optional async input.
//! No seat, GUI policy, udev database or device-quirk setup is involved.

mod discovery;
pub use discovery::{devices_named, DeviceInfo};
#[cfg(feature = "tokio")]
mod asynchronous;
#[cfg(feature = "tokio")]
pub use asynchronous::{AsyncDevice, SwitchStream};

use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr::NonNull;

/// Linux input-event-codes.h values used by the appliance.
pub mod codes {
    pub const EV_SYN: u16 = 0;
    pub const EV_KEY: u16 = 1;
    pub const EV_ABS: u16 = 3;
    pub const EV_SW: u16 = 5;
    pub const SYN_REPORT: u16 = 0;
    pub const KEY_VOLUMEUP: u16 = 115;
    pub const BTN_TOUCH: u16 = 0x14a;
    pub const ABS_X: u16 = 0;
    pub const ABS_Y: u16 = 1;
    pub const ABS_MT_POSITION_X: u16 = 0x35;
    pub const ABS_MT_POSITION_Y: u16 = 0x36;
    pub const ABS_MT_TRACKING_ID: u16 = 0x39;
    pub const SW_VIDEOOUT_INSERT: u16 = 0x08;
    pub const SW_LINEIN_INSERT: u16 = 0x0d;
}

#[allow(non_camel_case_types, non_snake_case, non_upper_case_globals, dead_code)]
mod ffi {
    include!(concat!(env!("OUT_DIR"), "/libevdev.rs"));
}
use ffi::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadEvent {
    Event(InputEvent),
    /// Events were lost. Cached state is not valid until SyncFinished.
    SyncStarted,
    /// All synchronization deltas were consumed; cached state is valid again.
    SyncFinished,
}

#[derive(Clone, Copy, Debug)]
pub struct AbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
}

/// Unique ownership of a libevdev context and its borrowed fd. No native
/// pointers or callbacks escape this wrapper. State mutation needs &mut self.
pub struct Device {
    dev: NonNull<libevdev>,
    file: File,
    syncing: bool,
}

// SAFETY: the context and fd have no thread affinity; they are uniquely owned,
// and this API installs no callbacks or thread-local userdata. Moving ownership
// between Tokio worker threads cannot create concurrent access. Device remains
// !Sync (NonNull is !Sync), so a shared reference cannot cross threads.
unsafe impl Send for Device {}

impl Device {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        // libevdev requires the fd queue to be drained before its initial state
        // snapshot. Do not replay events older than that snapshot at startup.
        let mut buffer = [0u8; std::mem::size_of::<ffi::input_event>() * 64];
        loop {
            match file.read(&mut buffer) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
                Ok(0) => return Err(io::Error::from_raw_os_error(libc::ENODEV)),
                Ok(_) => {}
            }
        }
        let mut ptr = std::ptr::null_mut();
        // SAFETY: ptr is writable; file stays open until after libevdev_free.
        let rc = unsafe { libevdev_new_from_fd(file.as_raw_fd(), &mut ptr) };
        if rc < 0 {
            return Err(io::Error::from_raw_os_error(-rc));
        }
        Ok(Self {
            dev: NonNull::new(ptr).ok_or_else(|| io::Error::other("null libevdev device"))?,
            file,
            syncing: false,
        })
    }

    pub fn name(&self) -> String {
        // SAFETY: self owns dev and its NUL-terminated name throughout this call.
        let ptr = unsafe { libevdev_get_name(self.dev.as_ptr()) };
        if ptr.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    pub fn has_event(&self, kind: u16, code: u16) -> bool {
        // SAFETY: self owns a valid, initialized libevdev context.
        unsafe { libevdev_has_event_code(self.dev.as_ptr(), kind as _, code as _) != 0 }
    }

    /// Cached state, valid after initialization and outside synchronization.
    pub fn event_value(&self, kind: u16, code: u16) -> i32 {
        unsafe { libevdev_get_event_value(self.dev.as_ptr(), kind as _, code as _) }
    }

    pub fn abs_info(&self, code: u16) -> Option<AbsInfo> {
        // SAFETY: copy the library-owned result before returning to the caller.
        unsafe { libevdev_get_abs_info(self.dev.as_ptr(), code as _).as_ref() }.map(|a| AbsInfo {
            value: a.value,
            minimum: a.minimum,
            maximum: a.maximum,
        })
    }

    pub fn slot_count(&self) -> usize {
        unsafe { libevdev_get_num_slots(self.dev.as_ptr()) }.max(0) as usize
    }

    pub fn slot_value(&self, slot: usize, code: u16) -> Option<i32> {
        if slot >= self.slot_count() || !self.has_event(codes::EV_ABS, code) {
            return None;
        }
        // SAFETY: slot is bounded by the actual slot count, and dev is valid.
        Some(unsafe { libevdev_get_slot_value(self.dev.as_ptr(), slot as _, code as _) })
    }

    /// Read normal events or recovery boundaries. During recovery, libevdev's
    /// synthetic deltas are drained internally; consumers sample the repaired
    /// cache at SyncFinished. No policy-specific cancellation/value is invented.
    /// WouldBlock means both the library and kernel queues are drained.
    pub fn read_event(&mut self) -> io::Result<ReadEvent> {
        loop {
            let mut event = MaybeUninit::<ffi::input_event>::uninit();
            // SAFETY: event is writable; libevdev initializes it on success.
            let rc = unsafe {
                libevdev_next_event(
                    self.dev.as_ptr(),
                    if self.syncing {
                        LIBEVDEV_READ_FLAG_SYNC
                    } else {
                        LIBEVDEV_READ_FLAG_NORMAL
                    },
                    event.as_mut_ptr(),
                )
            };
            if rc == -libc::EAGAIN && self.syncing {
                self.syncing = false;
                return Ok(ReadEvent::SyncFinished);
            }
            if rc == -libc::EINTR {
                continue;
            }
            if rc < 0 {
                return Err(io::Error::from_raw_os_error(-rc));
            }
            if rc == LIBEVDEV_READ_STATUS_SYNC as i32 && !self.syncing {
                self.syncing = true;
                return Ok(ReadEvent::SyncStarted);
            }
            if self.syncing {
                continue;
            }
            let event = unsafe { event.assume_init() };
            return Ok(ReadEvent::Event(InputEvent {
                kind: event.type_,
                code: event.code,
                value: event.value,
            }));
        }
    }
}

impl AsRawFd for Device {
    fn as_raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: unique ownership; the fd is still open during this destructor.
        unsafe { libevdev_free(self.dev.as_ptr()) };
    }
}
