// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! inotify watch over the store tree so external edits broadcast
//! `Event.files_changed` alongside API mutations.
//!
//! To avoid event floods during large uploads:
//!   - `MODIFY` is omitted (changes surface on `CREATE` / `CLOSE_WRITE`).
//!   - `.partial` files are ignored; the finalizing rename surfaces instead.
//!   - Bursts coalesce until [`QUIET`] elapses or [`MAX_DELAY`] is hit.
//!
//! API mutations therefore trigger a second echo broadcast; this is deliberate
//! because `files_changed` only asks clients to re-list, and echo suppression
//! would race with concurrent external edits.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use futures_util::StreamExt as _;
use inotify::{Event, EventMask, EventStream, Inotify, WatchDescriptor, WatchMask, Watches};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// Asked for on every watched directory. `MODIFY` is deliberately absent
/// (see the module docs); `ATTRIB` carries chmod, which moves the wire
/// `writable` flag; `EXCL_UNLINK` drops events for files someone still
/// holds open after unlinking; `ONLYDIR` makes the add fail rather than
/// watch a path that turned into a file underneath us.
const MASK: WatchMask = WatchMask::CREATE
    .union(WatchMask::DELETE)
    .union(WatchMask::MOVED_FROM)
    .union(WatchMask::MOVED_TO)
    .union(WatchMask::CLOSE_WRITE)
    .union(WatchMask::ATTRIB)
    .union(WatchMask::EXCL_UNLINK)
    .union(WatchMask::ONLYDIR);

/// Quiet time before a burst is broadcast.
const QUIET: Duration = Duration::from_millis(300);
/// Ceiling on how long a burst that never falls quiet may delay one.
const MAX_DELAY: Duration = Duration::from_secs(2);
/// Watched-directory ceiling. A store with more directories than this is
/// not a store any more; the cap bounds kernel memory either way.
const MAX_WATCHES: usize = 4096;
/// Paths per broadcast before a burst collapses to its directories.
const MAX_PATHS: usize = 256;
/// Read buffer. Events are 16 bytes plus a padded name, so this holds a
/// few hundred of them per syscall.
const READ_BUF: usize = 16 * 1024;

/// The watch set: inotify has no recursive mode, so every directory in
/// the tree carries its own watch and `dirs` maps the kernel's watch
/// descriptors back to store-relative directory paths ("" = the root).
struct Watcher {
    watches: Watches,
    root: PathBuf,
    dirs: HashMap<WatchDescriptor, String>,
}

impl Watcher {
    /// Set up the watch set and the event stream that feeds it. The
    /// stream owns the inotify instance; `Watches` is an independent
    /// handle onto the same descriptor, which is what lets the tree be
    /// re-walked while the stream is being polled.
    fn new(root: PathBuf) -> eyre::Result<(Self, EventStream<Vec<u8>>)> {
        let inotify = Inotify::init().wrap_err("inotify_init failed")?;
        let mut watcher = Self {
            watches: inotify.watches(),
            root,
            dirs: HashMap::new(),
        };
        watcher.add_tree("", None);
        if watcher.dirs.is_empty() {
            return Err(eyre::eyre!("cannot watch {}", watcher.root.display()));
        }
        debug!(
            "watching {} directories under {}",
            watcher.dirs.len(),
            watcher.root.display()
        );
        let stream = inotify
            .into_event_stream(vec![0u8; READ_BUF])
            .wrap_err("cannot read inotify events")?;
        Ok((watcher, stream))
    }

    fn abs(&self, rel: &str) -> PathBuf {
        if rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel)
        }
    }

    /// Recursively watch `rel`, optionally recording pre-existing entries in
    /// `found` (for dirs created or moved in before the watch was added).
    /// Vanished or unreadable directories are skipped.
    fn add_tree(&mut self, rel: &str, mut found: Option<&mut BTreeSet<String>>) {
        let mut stack = vec![rel.to_string()];
        while let Some(dir) = stack.pop() {
            if self.dirs.len() >= MAX_WATCHES {
                warn!("file watch limit reached ({MAX_WATCHES} directories); {dir:?} is unwatched");
                return;
            }
            // Re-adding an existing path returns its current descriptor,
            // so a rescan is idempotent.
            let abs = self.abs(&dir);
            match self.watches.add(&abs, MASK) {
                Ok(wd) => {
                    self.dirs.insert(wd, dir.clone());
                }
                Err(e) => {
                    debug!("cannot watch {dir:?}: {e}");
                    continue;
                }
            }
            let Ok(entries) = std::fs::read_dir(&abs) else { continue };
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else { continue };
                if name.ends_with(super::PARTIAL_SUFFIX) {
                    continue;
                }
                let path = join(&dir, &name);
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(path.clone());
                }
                if let Some(found) = found.as_deref_mut() {
                    found.insert(path);
                }
            }
        }
    }

    /// Forget `rel` and everything below it — the subtree was deleted, or
    /// moved somewhere the watch descriptors would keep reporting stale
    /// paths (a move out of the tree leaves the watches valid).
    fn drop_tree(&mut self, rel: &str) {
        let doomed: Vec<WatchDescriptor> = self
            .dirs
            .iter()
            .filter(|(_, p)| {
                p.as_str() == rel || p.strip_prefix(rel).is_some_and(|r| r.starts_with('/'))
            })
            .map(|(wd, _)| wd.clone())
            .collect();
        for wd in doomed {
            self.dirs.remove(&wd);
            // Best effort: a watch the kernel already retired (its
            // directory is gone) fails with EINVAL, which is the state we
            // were asking for anyway.
            let _ = self.watches.remove(wd);
        }
    }

    fn handle(&mut self, event: &Event<OsString>, out: &mut BTreeSet<String>) {
        if event.mask.contains(EventMask::Q_OVERFLOW) {
            // The kernel dropped events we will never see. Rescan for
            // directories that appeared meanwhile and tell clients to
            // re-list everything we watch.
            warn!("file watch queue overflowed; re-listing the store");
            out.extend(self.dirs.values().cloned());
            self.add_tree("", None);
            return;
        }
        if event.mask.contains(EventMask::IGNORED) {
            // The kernel retired this watch (its directory is gone).
            self.dirs.remove(&event.wd);
            return;
        }
        let Some(dir) = self.dirs.get(&event.wd).cloned() else { return };
        // Events on the watched directory itself carry no name; the
        // parent's watch reports those, so they are redundant here. A
        // name that is not UTF-8 cannot be expressed on the wire.
        let Some(name) = event.name.as_ref().and_then(|n| n.to_str()) else { return };
        if name.is_empty() || name.ends_with(super::PARTIAL_SUFFIX) {
            return;
        }
        let path = join(&dir, name);
        if event.mask.contains(EventMask::ISDIR) {
            if event
                .mask
                .intersects(EventMask::CREATE | EventMask::MOVED_TO)
            {
                self.add_tree(&path, Some(out));
            } else if event
                .mask
                .intersects(EventMask::DELETE | EventMask::MOVED_FROM)
            {
                self.drop_tree(&path);
            }
        }
        out.insert(path);
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Broadcast a coalesced burst, collapsing an implausibly large one to
/// the directories it touched: past a few hundred entries the individual
/// paths stop being useful to a client that re-lists anyway, and the
/// message should not grow without bound.
fn flush(pending: &mut BTreeSet<String>) {
    if pending.is_empty() {
        return;
    }
    let mut paths: Vec<String> = std::mem::take(pending).into_iter().collect();
    if paths.len() > MAX_PATHS {
        let dirs: BTreeSet<&str> = paths
            .iter()
            .map(|p| p.rsplit_once('/').map_or("", |(d, _)| d))
            .collect();
        debug!(
            "collapsing {} changed paths to {} directories",
            paths.len(),
            dirs.len()
        );
        paths = dirs.into_iter().map(str::to_string).collect();
        if paths.len() > MAX_PATHS {
            warn!(
                "{} changed directories; reporting the first {MAX_PATHS}",
                paths.len()
            );
            paths.truncate(MAX_PATHS);
        }
    }
    super::notify(paths);
}

/// Supervisor task: watch the store tree and broadcast outside changes.
/// Non-fatal — losing it costs live refreshes for out-of-band edits, not
/// the file store.
pub async fn run(shutdown: CancellationToken) -> eyre::Result<()> {
    let (mut watcher, mut events) = Watcher::new(super::store().root.clone())?;
    let mut pending: BTreeSet<String> = BTreeSet::new();
    let mut burst_start = Instant::now();
    let mut last_event = Instant::now();
    loop {
        let deadline =
            (!pending.is_empty()).then(|| (last_event + QUIET).min(burst_start + MAX_DELAY));
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = sleep_until(deadline) => flush(&mut pending),
            event = events.next() => {
                let event = event
                    .ok_or_else(|| eyre::eyre!("inotify stream ended"))?
                    .wrap_err("inotify read failed")?;
                if pending.is_empty() {
                    burst_start = Instant::now();
                }
                last_event = Instant::now();
                watcher.handle(&event, &mut pending);
            }
        }
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
