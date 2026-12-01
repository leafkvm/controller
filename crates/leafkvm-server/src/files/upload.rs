// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Resumable upload sessions — one model behind both planes: the inline
//! upload_file_chunk action and the HTTP HEAD/PATCH endpoints append at
//! the same committed offset (see files.proto).
//!
//! A partial upload is a sibling file named `<final>.<declared>.partial`;
//! the declared size lives in the name and the committed offset is simply
//! the file's length, so partials survive restarts with no sidecar
//! metadata. Sessions (upload ids) are in-memory only — re-Begin resumes
//! a surviving partial.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::fd::AsRawFd as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cap_std::fs::MetadataExt as _;

use leafkvm_common::proto;

use super::{
    child_of, dir, fail, parent_of, prepare_parent, referenced, store, validate, Error,
    PARTIAL_SUFFIX,
};

pub struct Session {
    pub rel_path: String,
    pub declared: u64,
    /// The partial's own store path, `<final>.<declared>.partial`.
    pub partial: String,
    id: String,
    /// Serializes writers across planes. Try-locked, never awaited: a
    /// second concurrent writer is a client bug and is answered "busy".
    pub writer: tokio::sync::Mutex<()>,
}

#[derive(Default)]
pub struct Sessions(Mutex<Table>);

#[derive(Default)]
struct Table {
    by_id: HashMap<String, Arc<Session>>,
    by_path: HashMap<String, String>,
    last_write: Option<Instant>,
}

/// How long after its last write an upload still counts as running, for
/// [`writing`]: clients pause between chunks, and nothing tells us when
/// they gave up.
const WRITE_IDLE: Duration = Duration::from_secs(10);

pub fn note_write() {
    store().uploads.0.lock().unwrap().last_write = Some(Instant::now());
}

pub fn writing() -> bool {
    let table = store().uploads.0.lock().unwrap();
    table.last_write.is_some_and(|t| t.elapsed() < WRITE_IDLE)
        || table.by_id.values().any(|s| s.writer.try_lock().is_err())
}

/// Rejects uploads while a URL download is active (one transfer at a time).
pub fn check_no_download() -> Result<(), Error> {
    match super::url_download::active_path() {
        Some(path) => Err(fail(
            "a download is in progress",
            format!("{path} is downloading; wait for it or cancel it"),
        )),
        None => Ok(()),
    }
}

pub fn get(id: &str) -> Option<Arc<Session>> {
    store().uploads.0.lock().unwrap().by_id.get(id).cloned()
}

pub fn invalidate(path: &str) {
    let mut table = store().uploads.0.lock().unwrap();
    if let Some(id) = table.by_path.remove(path) {
        table.by_id.remove(&id);
    }
}

pub fn invalidate_under(path: &str) {
    let mut table = store().uploads.0.lock().unwrap();
    let doomed: Vec<String> = table
        .by_path
        .keys()
        .filter(|p| *p == path || p.strip_prefix(path).is_some_and(|r| r.starts_with('/')))
        .cloned()
        .collect();
    for p in doomed {
        if let Some(id) = table.by_path.remove(&p) {
            table.by_id.remove(&id);
        }
    }
}

/// `<final>.<declared>.partial` -> (final name, declared size).
pub fn parse_partial_name(name: &str) -> Option<(String, u64)> {
    let rest = name.strip_suffix(PARTIAL_SUFFIX)?;
    let (final_name, digits) = rest.rsplit_once('.')?;
    if final_name.is_empty() {
        return None;
    }
    Some((final_name.to_string(), digits.parse().ok()?))
}

pub(super) fn partial_path(final_path: &str, declared: u64) -> String {
    format!("{final_path}.{declared}{PARTIAL_SUFFIX}")
}

/// Every on-disk partial belonging to `final_path`, whatever size it was
/// declared with, as (path, declared, committed bytes). A partial that
/// is not a regular file is reported with no committed bytes, so callers
/// discard it instead of resuming onto it.
fn find_partials(final_path: &str) -> std::io::Result<Vec<(String, u64, Option<u64>)>> {
    let parent = parent_of(final_path);
    let name = final_path.rsplit('/').next().unwrap_or(final_path);
    let mut found = Vec::new();
    for entry in super::read_dir(parent)? {
        let entry = entry?;
        let Ok(entry_name) = entry.file_name().into_string() else { continue };
        if let Some((final_name, declared)) = parse_partial_name(&entry_name) {
            if final_name == name {
                let committed = entry
                    .metadata()
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|m| m.len());
                found.push((child_of(parent, &entry_name), declared, committed));
            }
        }
    }
    Ok(found)
}

pub(super) fn remove_partials(final_path: &str) -> std::io::Result<usize> {
    let partials = find_partials(final_path)?;
    let n = partials.len();
    for (path, _, _) in partials {
        dir().remove_file(path)?;
    }
    Ok(n)
}

pub fn begin(
    path: &str,
    size: u64,
    overwrite: bool,
) -> Result<proto::BeginFileUploadResponse, Error> {
    check_no_download()?;
    Ok(match open(path, size, overwrite)? {
        Opened::Complete => proto::BeginFileUploadResponse {
            upload_id: String::new(),
            offset: size,
        },
        Opened::Session(session, offset) => proto::BeginFileUploadResponse {
            upload_id: session.id.clone(),
            offset,
        },
    })
}

pub enum Opened {
    /// Nothing left to transfer: the file is already in place.
    Complete,
    /// A session and its committed offset.
    Session(Arc<Session>, u64),
}

/// [`begin`] without the download check: also the download's own way in.
pub(super) fn open(path: &str, size: u64, overwrite: bool) -> Result<Opened, Error> {
    validate(path)?;
    prepare_parent(path)?;
    match dir().symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(fail(
                "destination exists",
                format!("{path:?} is not a regular file"),
            ));
        }
        Ok(_) => {
            if !overwrite {
                return Err(fail(
                    "destination exists",
                    format!("{path:?}; set overwrite to replace it"),
                ));
            }
            if let Some(reason) = referenced(path) {
                return Err(fail("file is in use", reason));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(fail("filesystem error", e)),
    }

    // Resume a matching partial; discard mismatched (or oversized) ones.
    let partial = partial_path(path, size);
    let mut offset = 0;
    let mut changed = false;
    for (stale, declared, committed) in
        find_partials(path).map_err(|e| fail("filesystem error", e))?
    {
        match committed {
            Some(len) if declared == size && len <= size => offset = len,
            _ => {
                dir()
                    .remove_file(&stale)
                    .map_err(|e| fail("filesystem error", e))?;
                changed = true;
            }
        }
    }

    // A resumed partial keeps the blocks reserved for it, which statvfs
    // already counts as used.
    let reserved = match offset {
        0 => 0,
        _ => dir()
            .symlink_metadata(&partial)
            .map(|m| m.blocks() * 512)
            .unwrap_or(0),
    };
    let needed = size.saturating_sub(reserved.max(offset));
    super::check_free_space(needed)?;

    if offset == 0 {
        dir()
            .create(&partial)
            .map_err(|e| fail("cannot create upload", e))?;
        changed = true;
    }

    if offset == size {
        // Nothing (left) to transfer: a zero-size upload, or a partial a
        // crash left fully written. Finalize right here; the returned
        // offset == size tells the client it is done.
        commit(&partial, path).map_err(|e| fail("cannot create file", e))?;
        invalidate(path);
        super::notify(vec![path.to_string()]);
        return Ok(Opened::Complete);
    }

    if let Err(e) = preallocate(&partial, size) {
        if offset == 0 {
            let _ = dir().remove_file(&partial);
        }
        if changed {
            super::notify(vec![path.to_string()]);
        }
        return Err(e);
    }

    let id = leafkvm_common::utils::random_string(32, "0123456789abcdef");
    let session = Arc::new(Session {
        rel_path: path.to_string(),
        declared: size,
        partial,
        id: id.clone(),
        writer: tokio::sync::Mutex::new(()),
    });
    {
        let mut table = store().uploads.0.lock().unwrap();
        // One writer per path: a new Begin invalidates the previous id.
        if let Some(old) = table.by_path.insert(path.to_string(), id.clone()) {
            table.by_id.remove(&old);
        }
        table.by_id.insert(id.clone(), session.clone());
    }
    if changed {
        super::notify(vec![path.to_string()]);
    }
    Ok(Opened::Session(session, offset))
}

/// Reserves the partial's full size without changing its length (which
/// is the committed offset), so a started transfer cannot run out of
/// space. Filesystems that can't are left to fill up as they go.
pub(super) fn preallocate(partial: &str, size: u64) -> Result<(), Error> {
    let file = dir()
        .open_with(partial, cap_std::fs::OpenOptions::new().write(true))
        .map_err(|e| fail("cannot open upload", e))?;
    let len = libc::off_t::try_from(size).map_err(|_| fail("invalid size", size))?;
    // SAFETY: plain syscall on a descriptor we own.
    if unsafe { libc::fallocate(file.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, 0, len) } == 0 {
        return Ok(());
    }
    match std::io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::EOPNOTSUPP) => Ok(()),
        e if e.raw_os_error() == Some(libc::ENOSPC) => Err(fail("not enough free space", e)),
        e => Err(fail("cannot reserve space", e)),
    }
}

pub fn open_append(session: &Session) -> std::io::Result<std::fs::File> {
    let opts = cap_std::fs::OpenOptions::new().append(true).clone();
    Ok(dir().open_with(&session.partial, &opts)?.into_std())
}

/// The committed offset: the partial's on-disk length. Errors if the
/// partial vanished underneath the session (which also invalidates it).
pub fn committed(session: &Session) -> Result<u64, Error> {
    match dir().symlink_metadata(&session.partial) {
        Ok(meta) => Ok(meta.len()),
        Err(e) => {
            invalidate(&session.rel_path);
            Err(fail("upload no longer exists", e))
        }
    }
}

/// The inline plane's PATCH: append one chunk at the committed offset.
pub fn chunk(id: &str, offset: u64, data: &[u8]) -> Result<proto::UploadFileChunkResponse, Error> {
    check_no_download()?;
    if data.len() as u64 > super::INLINE_CHUNK_CAP {
        return Err(fail(
            "chunk too large",
            format!(
                "{} > {} byte inline cap",
                data.len(),
                super::INLINE_CHUNK_CAP
            ),
        ));
    }
    let session = get(id).ok_or_else(|| {
        fail(
            "unknown upload id",
            "invalidated or finalized; begin_file_upload again",
        )
    })?;
    let Ok(_guard) = session.writer.try_lock() else {
        return Err(fail("upload busy", "another writer holds this upload"));
    };
    let current = committed(&session)?;
    if offset != current {
        return Err(fail(
            "offset mismatch",
            format!("committed offset is {current}"),
        ));
    }
    let new = current + data.len() as u64;
    if new > session.declared {
        return Err(fail(
            "chunk exceeds declared size",
            format!("{new} > {}", session.declared),
        ));
    }
    note_write();
    let mut file = open_append(&session).map_err(|e| fail("cannot open upload", e))?;
    file.write_all(data).map_err(|e| fail("write failed", e))?;
    drop(file);
    if new == session.declared {
        finalize(&session)?;
    }
    Ok(proto::UploadFileChunkResponse { offset: new })
}

/// Flush a fully written partial into place: fsync the data, rename
/// atomically, then fsync the directory so the rename itself survives a
/// power cut.
fn commit(partial: &str, final_path: &str) -> std::io::Result<()> {
    let file = dir().open(partial)?;
    super::url_download::forget_source(&file);
    file.sync_all()?;
    dir().rename(partial, dir(), final_path)?;
    if let Ok(parent) = dir().open_dir(parent_of(final_path)) {
        let _ = parent.into_std_file().sync_all();
    }
    Ok(())
}

/// The declared size has been reached: commit, retire the session,
/// broadcast. The caller holds the writer lock.
pub fn finalize(session: &Session) -> Result<(), Error> {
    commit(&session.partial, &session.rel_path).map_err(|e| fail("finalize failed", e))?;
    {
        let mut table = store().uploads.0.lock().unwrap();
        table.by_id.remove(&session.id);
        if table.by_path.get(&session.rel_path) == Some(&session.id) {
            table.by_path.remove(&session.rel_path);
        }
    }
    super::notify(vec![session.rel_path.clone()]);
    Ok(())
}
