// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The device file store (`files.proto`): one rooted tree on the data
//! partition holding user-managed files (`media/`, `macros/`, screenshots,
//! etc.).
//!
//! Wire paths are resolved through a cap-std [`Dir`] handle (`openat2`
//! `RESOLVE_BENEATH` where supported), keeping access inside the tree at the
//! kernel level while [`validate`] enforces wire path grammar. Operations that
//! stat first use `symlink_metadata` and reject symlinks as non-store content.
//! Mutations broadcast `Event.files_changed` and `file_store_space` via
//! [`notify`]; external changes are picked up by [`watch`].

pub mod image;
pub mod summary;
pub mod upload;
pub mod url_download;
pub mod watch;

use std::io::Write as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use cap_std::ambient_authority;
use cap_std::fs::{Dir, FileExt as _, Metadata, MetadataExt as _};
use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto::{self, property::Prop};
use tokio_util::sync::CancellationToken;

use crate::properties::{Bus, PropertySource, Registry};

const MEDIA_DIR: &str = "media";
/// Stored Rhai macros (macros: one `<name>.rhai` each); created at boot.
const MACROS_DIR: &str = "macros";
/// Web terminal startup shell script seeded on first boot.
const KVMRC_FILE: &str = ".kvmrc";
/// Name suffix reserved for the upload machinery (see upload.rs); the
/// path grammar rejects it, and listings never show raw `.partial` names.
const PARTIAL_SUFFIX: &str = ".partial";
/// Largest data payload of one inline transfer message, both directions:
/// read_file responses are clamped to it, upload_file_chunk data over it
/// is rejected. Sized so a whole rpc message (chunk + protobuf envelope)
/// stays under the WebRTC transport's 1 MiB message cap.
pub const INLINE_CHUNK_CAP: u64 = 960 * 1024;
/// Percentage of the partition user file content may not take, capped at
/// [`RESERVE_MAX_BYTES`]
pub const RESERVE_PERCENT: u64 = 5;
pub const RESERVE_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Operation failure in the wire Error shape: a stable message plus a
/// free-form detail for the human.
#[derive(Debug)]
pub struct Error {
    pub message: String,
    pub detail: String,
}

pub(crate) fn fail(message: &str, detail: impl std::fmt::Display) -> Error {
    Error {
        message: message.to_string(),
        detail: detail.to_string(),
    }
}

struct Store {
    /// Store root as an ambient path for APIs that require one (inotify,
    /// statvfs, seeding, OTA).
    root: PathBuf,
    /// The store root as a capability. Everything the wire can reach is
    /// resolved through this handle.
    dir: Dir,
    bus: Bus,
    uploads: upload::Sessions,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn store() -> &'static Store {
    STORE
        .get()
        .expect("files::init must be called before the file store is used")
}

/// The store root capability: the base every wire path resolves against.
pub(crate) fn dir() -> &'static Dir {
    &store().dir
}

/// Host path of the web terminal's `.kvmrc` startup file inside the store.
pub fn kvmrc_path() -> PathBuf {
    store().root.join(KVMRC_FILE)
}

/// Create the store layout and register file-store properties. Must be called once.
pub fn init(root: PathBuf, bus: Bus, registry: &mut Registry) -> eyre::Result<()> {
    std::fs::create_dir_all(&root)
        .wrap_err_with(|| format!("failed to create {}", root.display()))?;
    let handle = Dir::open_ambient_dir(&root, ambient_authority())
        .wrap_err_with(|| format!("failed to open {}", root.display()))?;
    registry.register(Box::new(SpaceSource));
    registry.register(Box::new(url_download::StateSource));
    let store = Store {
        root,
        dir: handle,
        bus,
        uploads: upload::Sessions::default(),
    };
    if STORE.set(store).is_err() {
        return Err(eyre::eyre!("files::init called twice"));
    }
    dir()
        .create_dir_all(MEDIA_DIR)
        .wrap_err_with(|| format!("failed to create {MEDIA_DIR}"))?;
    dir()
        .create_dir_all(MACROS_DIR)
        .wrap_err_with(|| format!("failed to create {MACROS_DIR}"))?;
    match dir().open_with(
        KVMRC_FILE,
        cap_std::fs::OpenOptions::new().write(true).create_new(true),
    ) {
        Ok(mut file) => file.write_all(include_bytes!("default_kvmrc")),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
    .wrap_err_with(|| format!("failed to create {KVMRC_FILE}"))?;
    Ok(())
}

// ---- Internal seeding ------------------------------------------------------

/// Synchronize one firmware-owned directory without rewriting unchanged files.
/// Changed files are replaced atomically, obsolete entries are removed, and
/// the directory is left read-only. Returns whether anything changed.
pub fn sync_readonly_dir(path: &str, files: &[(String, Vec<u8>)]) -> std::io::Result<bool> {
    let full = store().root.join(path);
    std::fs::create_dir_all(&full)?;

    let mut matches = true;
    let mut count = 0;
    for entry in std::fs::read_dir(&full)? {
        let entry = entry?;
        count += 1;
        let Some((_, expected)) = files
            .iter()
            .find(|(name, _)| entry.file_name() == name.as_str())
        else {
            matches = false;
            continue;
        };
        if !entry.file_type()?.is_file() || std::fs::read(entry.path())? != *expected {
            matches = false;
        }
    }
    if matches && count == files.len() {
        return Ok(false);
    }

    set_dir_readonly(path, false)?;
    let synced = (|| {
        for (name, expected) in files {
            let target = full.join(name);
            if std::fs::read(&target).is_ok_and(|current| current == *expected) {
                continue;
            }
            crate::config::atomic_write(&target, expected)?;
            let mut perms = std::fs::metadata(&target)?.permissions();
            perms.set_readonly(true);
            std::fs::set_permissions(target, perms)?;
        }
        for entry in std::fs::read_dir(&full)? {
            let entry = entry?;
            if files
                .iter()
                .any(|(name, _)| entry.file_name() == name.as_str())
            {
                continue;
            }
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
            } else {
                std::fs::remove_file(entry.path())?;
            }
        }
        std::fs::File::open(&full)?.sync_all()
    })();
    let locked = set_dir_readonly(path, true);
    synced.and(locked).map(|()| true)
}

/// Toggle the write bit on one store directory (seeding only).
pub fn set_dir_readonly(path: &str, readonly: bool) -> std::io::Result<()> {
    let full = store().root.join(path);
    if !full.exists() {
        std::fs::create_dir_all(&full)?;
    }
    let mut perms = std::fs::metadata(&full)?.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(readonly);
    std::fs::set_permissions(&full, perms)
}

/// Give up CAP_DAC_OVERRIDE so filesystem permission bits in the file store
/// bind the daemon even when it runs as root. Must run before the Tokio
/// runtime exists because capability sets are per-thread and inherited on
/// spawn. A no-op in the sense that no bits change when the capability is
/// already absent.
pub fn drop_dac_override() -> std::io::Result<()> {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::c_int,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
    const CAP_DAC_OVERRIDE: u32 = 1;

    let mut header = Header {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    let mut data = [Data::default(); 2];
    if unsafe { libc::syscall(libc::SYS_capget, &mut header, data.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mask = !(1u32 << CAP_DAC_OVERRIDE);
    data[0].effective &= mask;
    data[0].permitted &= mask;
    data[0].inheritable &= mask;
    if unsafe { libc::syscall(libc::SYS_capset, &header, data.as_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// ---- Paths -----------------------------------------------------------------

/// Enforce the wire path grammar (`files.proto`). Containment is enforced by
/// [`Dir`]; empty paths are only valid for `list_files`.
pub(crate) fn validate(path: &str) -> Result<(), Error> {
    if path.is_empty() {
        return Err(fail("invalid path", "the store root is not valid here"));
    }
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." || comp == ".." {
            return Err(fail("invalid path", format!("bad component in {path:?}")));
        }
        if comp.len() > 255 {
            return Err(fail("invalid path", "component longer than 255 bytes"));
        }
        if comp.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(fail("invalid path", "control character in path"));
        }
        if comp.ends_with(PARTIAL_SUFFIX) {
            return Err(fail(
                "invalid path",
                "names ending in .partial are reserved for uploads",
            ));
        }
    }
    Ok(())
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn child_of(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn mtime_ms(meta: &Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.into_std().duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

/// The wire `writable` flag: the owner-write bit, i.e. whether a
/// mutation would pass the kernel's check (CAP_DAC_OVERRIDE is dropped).
fn entry_writable(meta: &Metadata) -> bool {
    meta.mode() & 0o200 != 0
}

/// List a directory by store path. The root is "" on the wire, which
/// cap-std reads as the handle's own entries rather than as a path.
fn read_dir(path: &str) -> std::io::Result<cap_std::fs::ReadDir> {
    if path.is_empty() {
        dir().entries()
    } else {
        dir().read_dir(path)
    }
}

/// Create the missing parents of a destination. Under a read-only
/// directory this fails with the kernel's permission error.
pub(crate) fn prepare_parent(path: &str) -> Result<(), Error> {
    let parent = parent_of(path);
    if parent.is_empty() {
        return Ok(());
    }
    dir()
        .create_dir_all(parent)
        .map_err(|e| fail("cannot create parent directories", e))
}

/// Paths currently in use (inserted virtual media or active URL download);
/// blocks rename, delete, and overwrite.
fn referenced(path: &str) -> Option<String> {
    crate::storage::inserted_path()
        .filter(|p| p == path || p.strip_prefix(path).is_some_and(|r| r.starts_with('/')))
        .map(|p| format!("{p} is inserted as virtual media; eject it first"))
        .or_else(|| url_download::busy(path))
}

// ---- Actions ---------------------------------------------------------------

pub fn list(path: &str) -> Result<proto::ListFilesResponse, Error> {
    if !path.is_empty() {
        validate(path)?;
    }
    let listing =
        read_dir(path).map_err(|e| fail("cannot list directory", format!("{path:?}: {e}")))?;

    let mut entries = Vec::new();
    for entry in listing {
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().into_string() else { continue };
        // lstat, like std's DirEntry: a symlink reports as itself and
        // falls through to the kind check below, which drops it.
        let Ok(meta) = entry.metadata() else { continue };
        if let Some((final_name, expected)) = upload::parse_partial_name(&name) {
            if !meta.is_file() {
                continue; // something else wearing a partial's name
            }
            let download_url = dir()
                .open(child_of(path, &name))
                .ok()
                .and_then(|file| url_download::source_url(&file));
            entries.push(proto::FileEntry {
                name: final_name,
                kind: proto::FileKind::PartialUpload as i32,
                size: meta.len(),
                modified_at_unix_ms: mtime_ms(&meta),
                expected_size: expected,
                writable: true,
                summary: None,
                download_url,
            });
            continue;
        }
        if name.ends_with(PARTIAL_SUFFIX) {
            continue; // malformed upload leftovers stay invisible
        }
        let kind = if meta.is_dir() {
            proto::FileKind::Directory
        } else if meta.is_file() {
            proto::FileKind::Regular
        } else {
            continue; // sockets/devices/symlinks are not store content
        };
        let summary = (kind == proto::FileKind::Regular)
            .then(|| summary::sniff(&child_of(path, &name)))
            .flatten();
        entries.push(proto::FileEntry {
            name,
            kind: kind as i32,
            size: if kind == proto::FileKind::Regular {
                meta.len()
            } else {
                0
            },
            modified_at_unix_ms: mtime_ms(&meta),
            expected_size: 0,
            writable: entry_writable(&meta),
            summary,
            download_url: None,
        });
    }
    entries.sort_by(|a, b| (a.name.as_bytes(), a.kind).cmp(&(b.name.as_bytes(), b.kind)));
    Ok(proto::ListFilesResponse { entries })
}

pub fn read_range(path: &str, offset: u64, length: u32) -> Result<proto::ReadFileResponse, Error> {
    validate(path)?;
    // lstat first: the resolver would follow a link that stays inside
    // the store, and a link is not store content (see the module docs).
    if dir().symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        return Err(fail("not a regular file", path));
    }
    let file = dir()
        .open(path)
        .map_err(|e| fail("cannot open file", format!("{path:?}: {e}")))?;
    let meta = file.metadata().map_err(|e| fail("filesystem error", e))?;
    if !meta.is_file() {
        return Err(fail("not a regular file", path));
    }
    let size = meta.len();
    if offset > size {
        return Err(fail(
            "offset past end of file",
            format!("offset {offset}, file size {size}"),
        ));
    }
    let want = (length as u64).min(size - offset).min(INLINE_CHUNK_CAP) as usize;
    let mut data = vec![0u8; want];
    let mut filled = 0;
    while filled < want {
        match file.read_at(&mut data[filled..], offset + filled as u64) {
            Ok(0) => break, // truncated underneath us; the short read says so
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(fail("read failed", e)),
        }
    }
    data.truncate(filled);
    Ok(proto::ReadFileResponse {
        data,
        file_size: size,
        modified_at_unix_ms: mtime_ms(&meta),
    })
}

/// Read one complete store file for internal consumers such as macro playback.
pub(crate) fn read_all(path: &str, max_bytes: usize) -> Result<Vec<u8>, Error> {
    validate(path)?;
    if dir()
        .symlink_metadata(path)
        .is_ok_and(|meta| meta.is_symlink())
    {
        return Err(fail("not a regular file", path));
    }
    let file = dir()
        .open(path)
        .map_err(|e| fail("cannot open file", format!("{path:?}: {e}")))?;
    let meta = file.metadata().map_err(|e| fail("filesystem error", e))?;
    if !meta.is_file() {
        return Err(fail("not a regular file", path));
    }
    if meta.len() > max_bytes as u64 {
        return Err(fail(
            "file too large",
            format!("limit is {max_bytes} bytes"),
        ));
    }
    let mut data = vec![0; meta.len() as usize];
    file.read_exact_at(&mut data, 0)
        .map_err(|e| fail("read failed", e))?;
    Ok(data)
}

pub fn rename(from: &str, to: &str, overwrite: bool) -> Result<(), Error> {
    validate(from)?;
    validate(to)?;
    if to == from {
        return Err(fail(
            "invalid rename",
            "source and destination are the same path",
        ));
    }
    if to.strip_prefix(from).is_some_and(|r| r.starts_with('/')) {
        return Err(fail("invalid rename", "destination is inside the source"));
    }
    let meta = dir()
        .symlink_metadata(from)
        .map_err(|e| fail("cannot rename", format!("{from:?}: {e}")))?;
    if meta.is_symlink() {
        return Err(fail(
            "not store content",
            format!("{from:?} is a symbolic link"),
        ));
    }
    if let Some(reason) = referenced(from) {
        return Err(fail("file is in use", reason));
    }
    match dir().symlink_metadata(to) {
        Ok(dmeta) => {
            if !overwrite {
                return Err(fail(
                    "destination exists",
                    format!("{to:?}; set overwrite to replace it"),
                ));
            }
            if !(meta.is_file() && dmeta.is_file()) {
                return Err(fail(
                    "cannot overwrite",
                    "overwrite only replaces a regular file with a regular file",
                ));
            }
            if let Some(reason) = referenced(to) {
                return Err(fail("file is in use", reason));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => prepare_parent(to)?,
        Err(e) => return Err(fail("filesystem error", e)),
    }
    dir()
        .rename(from, dir(), to)
        .map_err(|e| fail("rename failed", e))?;
    crate::storage::file_moved(from, Some(to));
    notify(vec![from.to_string(), to.to_string()]);
    Ok(())
}

pub fn delete(path: &str, recursive: bool, partial_upload: bool) -> Result<(), Error> {
    validate(path)?;

    if partial_upload {
        if let Some(reason) = url_download::busy(path) {
            return Err(fail("file is in use", reason));
        }
        let removed = upload::remove_partials(path).map_err(|e| fail("delete failed", e))?;
        if removed == 0 {
            return Err(fail("no partial upload at path", path));
        }
        upload::invalidate(path);
        notify(vec![path.to_string()]);
        return Ok(());
    }

    let meta = dir()
        .symlink_metadata(path)
        .map_err(|e| fail("cannot delete", format!("{path:?}: {e}")))?;
    if let Some(reason) = referenced(path) {
        return Err(fail("file is in use", reason));
    }
    if meta.is_dir() {
        let empty = dir()
            .read_dir(path)
            .map_err(|e| fail("filesystem error", e))?
            .next()
            .is_none();
        if !empty && !recursive {
            return Err(fail(
                "directory not empty",
                "set recursive to delete its contents",
            ));
        }
        dir()
            .remove_dir_all(path)
            .map_err(|e| fail("delete failed", e))?;
        upload::invalidate_under(path);
    } else {
        // Unlink never follows its final component, so this removes a
        // symlink itself — the one operation the store allows on one, so
        // that junk dropped in from outside can still be cleaned up.
        dir()
            .remove_file(path)
            .map_err(|e| fail("delete failed", e))?;
    }
    crate::storage::file_moved(path, None);
    notify(vec![path.to_string()]);
    Ok(())
}

// ---- Virtual media support -------------------------------------------------

/// Resolve a regular store file to its ambient path and size for external
/// tools (e.g. OTA). Rejects symlinks.
pub fn resolve_for_kernel(path: &str) -> Result<(PathBuf, u64), Error> {
    validate(path)?;
    let meta = dir()
        .symlink_metadata(path)
        .map_err(|e| fail("cannot open file", format!("{path:?}: {e}")))?;
    if !meta.is_file() {
        return Err(fail("not a regular file", path));
    }
    Ok((store().root.join(path), meta.len()))
}

/// A virtual-media image, held open (see [`open_media_image`]).
pub struct MediaImage {
    file: std::fs::File,
    pub size: u64,
}

impl MediaImage {
    /// `/proc/self/fd/<n>` path for this open file so the kernel opens the
    /// validated inode directly. Valid only while `self` is alive.
    pub fn kernel_path(&self) -> PathBuf {
        use std::os::fd::AsRawFd as _;
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }
}

/// Open a store file for the virtual-media drive. Only regular files
/// under `media/` qualify: the path must name one there, and it is
/// resolved beneath a handle on `media/` itself (opened without
/// following a link), so neither `..` nor a link can reach the rest of
/// the store, let alone beyond it.
#[cfg(feature = "onboard_storage_emulation")]
pub fn open_media_image(path: &str) -> Result<MediaImage, Error> {
    use cap_std::fs::{OpenOptions, OpenOptionsExt as _};
    validate(path)?;
    let rest = path
        .strip_prefix(MEDIA_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .ok_or_else(|| {
            fail(
                "not a media file",
                format!("{path:?} is not under {MEDIA_DIR}/"),
            )
        })?;
    let mut options = OpenOptions::new();
    options.read(true);
    let media = dir()
        .open_with(
            MEDIA_DIR,
            options
                .clone()
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW),
        )
        .map_err(|e| fail("cannot open file", format!("{MEDIA_DIR}: {e}")))?;
    let media = Dir::from_std_file(media.into_std());
    let file = media
        .open_with(rest, options.custom_flags(libc::O_NOFOLLOW))
        .map_err(|e| fail("cannot open file", format!("{path:?}: {e}")))?;
    let meta = file.metadata().map_err(|e| fail("filesystem error", e))?;
    if !meta.is_file() {
        return Err(fail("not a regular file", path));
    }
    Ok(MediaImage {
        file: file.into_std(),
        size: meta.len(),
    })
}

// ---- HTTP download support -------------------------------------------------

/// Open a store file for the download endpoint: the handle itself plus
/// the size, mtime and basename the response headers need. The caller
/// streams this handle, so what it serves is the file we checked rather
/// than whatever the path names by the time it would be reopened.
pub fn open_download(path: &str) -> Result<(std::fs::File, u64, i64, String), Error> {
    validate(path)?;
    if crate::storage::writable_path().as_deref() == Some(path) {
        return Err(fail(
            "file is in use",
            format!("{path:?} is inserted as a read-write disk; eject it first"),
        ));
    }
    if dir().symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        return Err(fail("not a regular file", path));
    }
    let file = dir()
        .open(path)
        .map_err(|e| fail("cannot open file", format!("{path:?}: {e}")))?;
    let meta = file.metadata().map_err(|e| fail("filesystem error", e))?;
    if !meta.is_file() {
        return Err(fail("not a regular file", path));
    }
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    Ok((file.into_std(), meta.len(), mtime_ms(&meta), name))
}

// ---- Space property --------------------------------------------------------

fn reserve_bytes(total: u64) -> u64 {
    ((total as u128 * RESERVE_PERCENT as u128 / 100) as u64).min(RESERVE_MAX_BYTES)
}

pub fn space() -> proto::FileStoreSpace {
    let path =
        std::ffi::CString::new(store().root.as_os_str().as_bytes()).expect("store root has no NUL");
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
        return proto::FileStoreSpace::default();
    }
    let frsize = if st.f_frsize > 0 {
        st.f_frsize
    } else {
        st.f_bsize
    } as u64;
    let total = st.f_blocks as u64 * frsize;
    // use f_bfree, not f_bavail as the daemon is root.
    let free = st.f_bfree as u64 * frsize;
    proto::FileStoreSpace {
        bytes_used: total.saturating_sub(free),
        bytes_free: free.saturating_sub(reserve_bytes(total)),
    }
}

pub(crate) fn check_free_space(needed: u64) -> Result<(), Error> {
    let free = space().bytes_free;
    if needed > free {
        return Err(fail(
            "not enough free space",
            format!(
                "{} needed, {} free",
                leafkvm_common::utils::format_bytes(needed),
                leafkvm_common::utils::format_bytes(free)
            ),
        ));
    }
    Ok(())
}

struct SpaceSource;

impl PropertySource for SpaceSource {
    fn number(&self) -> u32 {
        Prop::FileStoreSpace(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::FileStoreSpace(space()))
    }
}

/// Supervisor task: the periodic re-broadcast of the volatile
/// file_store_space property (mutations refresh it immediately via
/// [`notify`]).
pub async fn broadcast_space(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = interval.tick() => bus.property(Prop::FileStoreSpace(space())),
        }
    }
}

pub(crate) fn notify(paths: Vec<String>) {
    let s = store();
    s.bus.event(proto::Event {
        event: Some(proto::event::Event::FilesChanged(proto::FilesChanged {
            paths,
        })),
    });
    s.bus.property(Prop::FileStoreSpace(space()));
}
