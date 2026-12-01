// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! inotify watcher for file-backed properties (e.g. `/userdata/netled.off`,
//! `/root/.ssh/authorized_keys`, `/userdata/tailscale/disable`).
//!
//! Subsystems call [`register`] during `init`. Watches are placed on each
//! file's parent directory (so marker files can be created/deleted) without
//! `MODIFY` (re-reading on close/rename instead of every `write(2)`). This is
//! purely a change signal — every read goes to disk.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Mutex;

use color_eyre::eyre::{self, WrapErr as _};
use futures_util::StreamExt as _;
use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use leafkvm_common::proto::property::Prop;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::Bus;

/// Everything that can make a file appear, vanish, change hands, or finish
/// being written. `MODIFY` is deliberately absent (see the module docs).
const MASK: WatchMask = WatchMask::CREATE
    .union(WatchMask::DELETE)
    .union(WatchMask::MOVED_FROM)
    .union(WatchMask::MOVED_TO)
    .union(WatchMask::CLOSE_WRITE);

/// Read buffer. A handful of events at a time, each 16 bytes plus a padded
/// name.
const READ_BUF: usize = 1024;

struct Registration {
    path: PathBuf,
    read: fn() -> Prop,
}

/// Filled by [`register`] during init and taken by [`run`] at startup.
/// `None` once taken, which is what makes both misuses loud rather than
/// silently unwatched.
static REGISTERED: Mutex<Option<Vec<Registration>>> = Mutex::new(Some(Vec::new()));

/// Watch `path` and broadcast `read()` whenever it changes — by anyone,
/// including this server's own setter for that property. `read` runs on
/// the watch task, so it must not block for long.
///
/// Call from the owning subsystem's `init`, before the task is spawned.
pub fn register(path: impl Into<PathBuf>, read: fn() -> Prop) {
    REGISTERED
        .lock()
        .unwrap()
        .as_mut()
        .expect("file_watch::register must run before the watch task starts")
        .push(Registration {
            path: path.into(),
            read,
        });
}

/// One registered property, plus what was last broadcast so an event that
/// changed nothing is not passed on.
struct Watched {
    dir: PathBuf,
    name: OsString,
    read: fn() -> Prop,
    last: Prop,
}

impl Watched {
    /// A registered path with no parent or no file name is a bug at the
    /// call site, not a runtime condition.
    fn new(reg: Registration) -> Self {
        let dir = reg
            .path
            .parent()
            .unwrap_or_else(|| panic!("{} has no parent", reg.path.display()))
            .to_path_buf();
        let name = reg
            .path
            .file_name()
            .unwrap_or_else(|| panic!("{} has no file name", reg.path.display()))
            .to_os_string();
        Self {
            dir,
            name,
            read: reg.read,
            last: (reg.read)(),
        }
    }

    fn refresh(&mut self, bus: &Bus) {
        let now = (self.read)();
        if now == self.last {
            return;
        }
        debug!("{} changed", self.dir.join(&self.name).display());
        self.last = now.clone();
        bus.property(now);
    }
}

pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let registered = REGISTERED
        .lock()
        .unwrap()
        .take()
        .expect("file_watch::run started twice");
    // Building these reads the current values, so it happens before the
    // watches go on: the refresh below then covers anything that changed
    // in between.
    let mut watched: Vec<Watched> = registered.into_iter().map(Watched::new).collect();
    if watched.is_empty() {
        debug!("no file-backed properties in this build");
        return Ok(());
    }

    let inotify = Inotify::init().wrap_err("inotify_init failed")?;
    let mut watches = inotify.watches();
    // Several properties may live in one directory, and one directory may
    // hold files nobody here cares about, so an event is matched on the
    // descriptor *and* the name.
    let mut dirs: HashMap<WatchDescriptor, Vec<usize>> = HashMap::new();
    for (i, w) in watched.iter().enumerate() {
        // A directory that is not there yet (`/root/.ssh` on a device
        // nobody has logged into) leaves that property readable but not
        // live. Retrying would mean watching the parent's parent, which
        // is more machinery than the case is worth.
        match watches.add(&w.dir, MASK) {
            Ok(wd) => dirs.entry(wd).or_default().push(i),
            Err(e) => warn!("cannot watch {}: {e}", w.dir.display()),
        }
    }
    if dirs.is_empty() {
        return Err(eyre::eyre!("no watchable directory for any file property"));
    }

    let mut stream = inotify
        .into_event_stream(vec![0u8; READ_BUF])
        .wrap_err("cannot read inotify events")?;

    for w in &mut watched {
        w.refresh(&bus);
    }

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            event = stream.next() => {
                let Some(event) = event else {
                    return Err(eyre::eyre!("inotify stream ended"));
                };
                let event = event.wrap_err("inotify read failed")?;
                // The kernel dropped events we will never see; every
                // value is suspect, so re-read the lot.
                if event.mask.contains(EventMask::Q_OVERFLOW) {
                    warn!("inotify queue overflowed; re-reading file properties");
                    for w in &mut watched {
                        w.refresh(&bus);
                    }
                    continue;
                }
                let Some(indices) = dirs.get(&event.wd) else { continue };
                let Some(name) = event.name.as_deref() else { continue };
                for i in indices.clone() {
                    if watched[i].name == name {
                        watched[i].refresh(&bus);
                    }
                }
            }
        }
    }
}
