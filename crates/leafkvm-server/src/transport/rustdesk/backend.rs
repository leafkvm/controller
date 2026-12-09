//! External Media & Input IPC server (`UNIX SOCK_SEQPACKET` + Protobuf + `memfd`).
//!
//! Serves RustDesk's `common_leafkvm` / `audio_service_leafkvm` /
//! `input_service_leafkvm` clients over a single socket path (default
//! `/tmp/leafkvm_rustdesk_socket`). Each RustDesk subsystem opens its own
//! connection and declares its role via the first `Up` message, giving
//! demand-driven video/audio capture and automatic key release on disconnect.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use color_eyre::eyre;
use leafkvm_common::proto as kvm_proto;
use prost::Message as _;
use tokio::io::unix::AsyncFd;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::input;
use crate::media::{audio, auto_bitrate, video};

use super::keymap::HeldKeys;
use super::proto as rd;

const SHM_HEADER_SIZE: usize = 4096;
const SHM_CAPACITY: usize = 4 * 1024 * 1024; // 4 MiB ring buffer
const INPUT_KEEPALIVE_INTERVAL: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// Async UNIX SOCK_SEQPACKET wrapper (zero external crate dependencies)
// ---------------------------------------------------------------------------

struct SeqpacketListener {
    inner: AsyncFd<OwnedFd>,
    path: PathBuf,
}

impl SeqpacketListener {
    fn bind(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(path);

        let fd = unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };

        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let path_bytes = path.as_os_str().as_encoded_bytes();
        if path_bytes.len() >= addr.sun_path.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seqpacket socket path too long",
            ));
        }
        for (i, &b) in path_bytes.iter().enumerate() {
            addr.sun_path[i] = b as libc::c_char;
        }
        let addr_len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1;

        let ret = unsafe {
            libc::bind(
                owned.as_raw_fd(),
                &addr as *const _ as *const libc::sockaddr,
                addr_len as libc::socklen_t,
            )
        };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o777));

        let ret = unsafe { libc::listen(owned.as_raw_fd(), 16) };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(Self {
            inner: AsyncFd::new(owned)?,
            path: path.to_path_buf(),
        })
    }

    async fn accept(&self) -> io::Result<SeqpacketConn> {
        loop {
            let mut guard = self.inner.readable().await?;
            let fd = unsafe {
                libc::accept4(
                    self.inner.as_raw_fd(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                )
            };
            if fd >= 0 {
                let owned = unsafe { OwnedFd::from_raw_fd(fd) };
                return Ok(SeqpacketConn {
                    inner: AsyncFd::new(owned)?,
                });
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }
            return Err(err);
        }
    }
}

impl Drop for SeqpacketListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct SeqpacketConn {
    inner: AsyncFd<OwnedFd>,
}

impl SeqpacketConn {
    async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut guard = self.inner.readable().await?;
            let n = unsafe {
                libc::recv(
                    self.inner.as_raw_fd(),
                    buf.as_mut_ptr() as *mut _,
                    buf.len(),
                    0,
                )
            };
            if n > 0 {
                return Ok(n as usize);
            }
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "peer closed seqpacket",
                ));
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }
            return Err(err);
        }
    }

    async fn send(&self, data: &[u8]) -> io::Result<()> {
        loop {
            let mut guard = self.inner.writable().await?;
            let n = unsafe {
                libc::send(
                    self.inner.as_raw_fd(),
                    data.as_ptr() as *const _,
                    data.len(),
                    libc::MSG_NOSIGNAL,
                )
            };
            if n >= 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }
            return Err(err);
        }
    }

    async fn send_with_fd(&self, data: &[u8], fd: RawFd) -> io::Result<()> {
        loop {
            let mut guard = self.inner.writable().await?;
            let mut iov = libc::iovec {
                iov_base: data.as_ptr() as *mut _,
                iov_len: data.len(),
            };
            let mut cmsg_buf = [0u8; 64];
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cmsg_buf.as_mut_ptr() as *mut _;
            msg.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as _) } as _;

            let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
            unsafe {
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as _) as _;
                std::ptr::copy_nonoverlapping(
                    &fd as *const RawFd as *const u8,
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
            }

            let n = unsafe { libc::sendmsg(self.inner.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) };
            if n >= 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                guard.clear_ready();
                continue;
            }
            return Err(err);
        }
    }

    async fn send_down(&self, msg: &rd::Down) -> io::Result<()> {
        self.send(&msg.encode_to_vec()).await
    }

    async fn recv_up(&self, buf: &mut [u8]) -> io::Result<rd::Up> {
        let n = self.recv(buf).await?;
        rd::Up::decode(&buf[..n])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("protobuf decode: {e}")))
    }
}

// ---------------------------------------------------------------------------
// Double-mapped memfd ring buffer with atomic header page
// ---------------------------------------------------------------------------

struct ShmRingBuffer {
    fd: OwnedFd,
    header_ptr: *mut u8,
    header_size: usize,
    data_ptr: *mut u8,
    capacity: usize,
    write_pos: usize,
}

unsafe impl Send for ShmRingBuffer {}

impl ShmRingBuffer {
    fn new(capacity: usize, header_size: usize) -> io::Result<Self> {
        let name = b"leafkvm-rd-shm\0";
        let raw_fd = unsafe { libc::memfd_create(name.as_ptr() as *const _, libc::MFD_CLOEXEC) };
        if raw_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let total_size = (header_size + capacity) as libc::off_t;
        if unsafe { libc::ftruncate(fd.as_raw_fd(), total_size) } < 0 {
            return Err(io::Error::last_os_error());
        }

        let header_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                header_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if header_ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }

        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                2 * capacity,
                libc::PROT_NONE,
                libc::MAP_ANONYMOUS | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            unsafe { libc::munmap(header_ptr, header_size) };
            return Err(io::Error::last_os_error());
        }

        let offset = header_size as libc::off_t;
        for target in [base, unsafe { (base as *mut u8).add(capacity) as *mut _ }] {
            let r = unsafe {
                libc::mmap(
                    target,
                    capacity,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED | libc::MAP_FIXED,
                    fd.as_raw_fd(),
                    offset,
                )
            };
            if r == libc::MAP_FAILED {
                unsafe {
                    libc::munmap(base, 2 * capacity);
                    libc::munmap(header_ptr, header_size);
                }
                return Err(io::Error::last_os_error());
            }
        }

        Ok(Self {
            fd,
            header_ptr: header_ptr as *mut u8,
            header_size,
            data_ptr: base as *mut u8,
            capacity,
            write_pos: 0,
        })
    }

    fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn write_frame(&mut self, data: &[u8]) -> Option<u32> {
        let len = data.len();
        if len == 0 || len > self.capacity {
            return None;
        }
        let offset = self.write_pos;
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.data_ptr.add(offset), len);
        }
        let aligned = (len + 7) & !7;
        self.write_pos = (self.write_pos + aligned) % self.capacity;

        let counter = unsafe { &*(self.header_ptr as *const AtomicU64) };
        counter.fetch_add(aligned as u64, Ordering::Release);

        Some(offset as u32)
    }
}

impl Drop for ShmRingBuffer {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.data_ptr as *mut _, 2 * self.capacity);
            libc::munmap(self.header_ptr as *mut _, self.header_size);
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn to_rd_input_state(s: &kvm_proto::VideoInputState) -> rd::VideoInputState {
    let (fps_num, fps_den) = s
        .timings
        .as_ref()
        .map(|t| (t.frame_rate_numerator as u32, t.frame_rate_denominator as u32))
        .unwrap_or((0, 0));
    rd::VideoInputState {
        is_connected: s.ready,
        width: s.width,
        height: s.height,
        fps_num,
        fps_den,
    }
}

fn parse_codecs(list: &[i32], fallback: i32) -> Vec<kvm_proto::VideoCodec> {
    let mut out = Vec::with_capacity(2);
    for &c in list {
        match rd::Codec::try_from(c).ok() {
            Some(rd::Codec::H264) if !out.contains(&kvm_proto::VideoCodec::H264) => {
                out.push(kvm_proto::VideoCodec::H264);
            }
            Some(rd::Codec::H265) if !out.contains(&kvm_proto::VideoCodec::H265) => {
                out.push(kvm_proto::VideoCodec::H265);
            }
            _ => {}
        }
    }
    if out.is_empty() {
        match rd::Codec::try_from(fallback).ok() {
            Some(rd::Codec::H265) => out.push(kvm_proto::VideoCodec::H265),
            Some(rd::Codec::H264) => out.push(kvm_proto::VideoCodec::H264),
            _ => {
                out.push(kvm_proto::VideoCodec::H264);
                out.push(kvm_proto::VideoCodec::H265);
            }
        }
    }
    out
}

fn feed_abr(source: auto_bitrate::SourceId, target_kbps: u32) {
    let clamped_kbps = target_kbps.clamp(100, 120_000);
    let bps = clamped_kbps.saturating_mul(1000);
    // Offset auto_bitrate's 0.8 headroom multiplier so target aligns with RustDesk's QoS bitrate.
    let estimate_bps = ((bps as f64) / 0.8).min(u32::MAX as f64) as u32;
    auto_bitrate::record_sample(
        source,
        auto_bitrate::Sample {
            estimate_bps,
            acked_bps: Some(bps),
            overuse: false,
            alr: false,
            loss_limited: false,
        },
    );
}

// ---------------------------------------------------------------------------
// Per-role connection handlers
// ---------------------------------------------------------------------------

async fn run_video_session(
    conn: SeqpacketConn,
    sub: rd::SubscribeVideo,
    shutdown: CancellationToken,
) {
    let mut ring = match ShmRingBuffer::new(SHM_CAPACITY, SHM_HEADER_SIZE) {
        Ok(r) => r,
        Err(e) => {
            warn!("rustdesk video: failed to allocate shm ring: {e}");
            return;
        }
    };

    let shm_down = rd::Down {
        union: Some(rd::down::Union::ShmFd(rd::ShmFd {
            capacity: SHM_CAPACITY as u32,
            header_size: SHM_HEADER_SIZE as u32,
        })),
    };
    if let Err(e) = conn.send_with_fd(&shm_down.encode_to_vec(), ring.fd()).await {
        warn!("rustdesk video: failed to send ShmFd: {e}");
        return;
    }

    let mut input_state_rx = video::subscribe_input_state();
    let initial_state = to_rd_input_state(&input_state_rx.borrow_and_update());
    let _ = conn
        .send_down(&rd::Down {
            union: Some(rd::down::Union::VideoInputState(initial_state)),
        })
        .await;

    let codecs = parse_codecs(&sub.supported_codecs, sub.preferred_codec);
    let mut stream = match video::open_stream(video::StreamRequirements {
        label: "rustdesk",
        codecs,
        supports_intra_refresh: sub.supports_intra_refresh,
        keyframe_interval_secs: None,
        supports_chroma444: false,
    }) {
        Ok(h) => h,
        Err(e) => {
            warn!("rustdesk video: open_stream failed: {e:#}");
            return;
        }
    };

    let abr_source = auto_bitrate::SourceId::new();
    let mut target_kbps: u32 = 2_000;
    feed_abr(abr_source, target_kbps);

    let mut abr_tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_reported_bitrate: u32 = 0;
    let mut seq: u64 = 0;
    let mut recv_buf = vec![0u8; 4096];

    info!("rustdesk video: session started");

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = abr_tick.tick() => {
                feed_abr(abr_source, target_kbps);
                let actual = video::bitrate_kbps();
                if actual > 0 && actual != last_reported_bitrate {
                    last_reported_bitrate = actual;
                    let _ = conn.send_down(&rd::Down {
                        union: Some(rd::down::Union::StreamInfo(rd::VideoStreamInfo {
                            codec: rd::Codec::Unspecified as i32,
                            actual_bitrate_kbps: actual,
                        })),
                    }).await;
                }
            }
            Ok(()) = input_state_rx.changed() => {
                let st = to_rd_input_state(&input_state_rx.borrow_and_update());
                if conn.send_down(&rd::Down {
                    union: Some(rd::down::Union::VideoInputState(st)),
                }).await.is_err() {
                    break;
                }
            }
            pkt = stream.recv() => {
                match pkt {
                    Ok(pkt) => {
                        if let Some(offset) = ring.write_frame(&pkt.data) {
                            seq = seq.wrapping_add(1);
                            let rd_codec = match pkt.codec {
                                kvm_proto::VideoCodec::H265 => rd::Codec::H265 as i32,
                                kvm_proto::VideoCodec::H264 => rd::Codec::H264 as i32,
                            };
                            let msg = rd::Down {
                                union: Some(rd::down::Union::FrameReady(rd::FrameReady {
                                    offset,
                                    length: pkt.data.len() as u32,
                                    metadata: Some(rd::FrameMetadata {
                                        is_key: pkt.keyframe,
                                        codec: rd_codec,
                                        pts_us: pkt.ts_us,
                                        seq,
                                    }),
                                })),
                            };
                            if conn.send_down(&msg).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!("rustdesk video: lagged by {n} frames, requesting keyframe");
                        stream.request_keyframe();
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            res = conn.recv_up(&mut recv_buf) => {
                match res {
                    Ok(up) => match up.union {
                        Some(rd::up::Union::SelectEncoder(sel)) => {
                            let new_codecs = parse_codecs(&sel.supported_codecs, sel.codec);
                            stream.update_requirements(video::StreamRequirements {
                                label: "rustdesk",
                                codecs: new_codecs,
                                supports_intra_refresh: sel.supports_intra_refresh,
                                keyframe_interval_secs: None,
                                supports_chroma444: false,
                            });
                            if sel.target_bitrate_kbps > 0 {
                                target_kbps = sel.target_bitrate_kbps;
                                feed_abr(abr_source, target_kbps);
                            }
                            debug!(
                                target_kbps,
                                ratio = sel.quality,
                                "rustdesk video: updated encoder config"
                            );
                        }
                        Some(rd::up::Union::RequestKeyframe(_)) => {
                            debug!("rustdesk video: keyframe requested");
                            stream.request_keyframe();
                        }
                        Some(rd::up::Union::RequestVideoInputState(_)) => {
                            let st = to_rd_input_state(&video::input_state());
                            if conn.send_down(&rd::Down {
                                union: Some(rd::down::Union::VideoInputState(st)),
                            }).await.is_err() {
                                break;
                            }
                        }
                        _ => {}
                    },
                    Err(e) => {
                        debug!("rustdesk video: peer disconnected: {e}");
                        break;
                    }
                }
            }
        }
    }

    auto_bitrate::forget(abr_source);
    info!("rustdesk video: session stopped (sent {seq} frames)");
}

async fn run_audio_session(conn: SeqpacketConn, shutdown: CancellationToken) {
    let mut stream = audio::open_stream();
    let _ = conn
        .send_down(&rd::Down {
            union: Some(rd::down::Union::AudioFormat(rd::AudioStreamFormat {
                present: true,
                encoding: rd::AudioEncoding::Opus as i32,
                sample_rate: 48_000,
                channels: 2,
            })),
        })
        .await;

    info!("rustdesk audio: session started");
    let mut recv_buf = [0u8; 512];

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            pkt = stream.recv() => {
                match pkt {
                    Ok(pkt) => {
                        let msg = rd::Down {
                            union: Some(rd::down::Union::AudioChunk(rd::AudioChunk {
                                pts_us: (pkt.seq * 1_000_000 / 48_000) as i64,
                                data: pkt.data.clone(),
                            })),
                        };
                        if conn.send_down(&msg).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            res = conn.recv(&mut recv_buf) => {
                if res.is_err() {
                    break;
                }
            }
        }
    }

    info!("rustdesk audio: session stopped");
}

async fn run_input_session(conn: SeqpacketConn, shutdown: CancellationToken) {
    let source = input::Source::new();
    let mut held = HeldKeys::default();
    let mut keepalive = tokio::time::interval(INPUT_KEEPALIVE_INTERVAL);
    let mut recv_buf = [0u8; 2048];

    info!("rustdesk input: session started");

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = keepalive.tick() => {
                if !held.is_empty() {
                    source.submit(held.to_report());
                }
            }
            res = conn.recv_up(&mut recv_buf) => {
                match res {
                    Ok(up) => {
                        if let Some(rd::up::Union::InputEvent(ev)) = up.union {
                            match ev.event {
                                Some(rd::input_event::Event::Key(k)) => {
                                    if held.update(k.evdev_code, k.down) {
                                        source.submit(held.to_report());
                                    }
                                }
                                Some(rd::input_event::Event::ReleaseAll(_)) => {
                                    held.clear();
                                    source.submit(held.to_report());
                                }
                                Some(rd::input_event::Event::MouseAbs(m)) => {
                                    source.submit(kvm_proto::InputReport {
                                        report: Some(kvm_proto::input_report::Report::AbsMouse(
                                            kvm_proto::AbsMouseReport {
                                                x: m.x as i32,
                                                y: m.y as i32,
                                                buttons: m.buttons,
                                            },
                                        )),
                                    });
                                }
                                Some(rd::input_event::Event::MouseRel(m)) => {
                                    source.submit(kvm_proto::InputReport {
                                        report: Some(kvm_proto::input_report::Report::RelMouse(
                                            kvm_proto::RelMouseReport {
                                                dx: m.dx,
                                                dy: m.dy,
                                                buttons: m.buttons,
                                            },
                                        )),
                                    });
                                }
                                Some(rd::input_event::Event::MouseWheel(w)) => {
                                    source.submit(kvm_proto::InputReport {
                                        report: Some(kvm_proto::input_report::Report::Wheel(
                                            kvm_proto::WheelReport {
                                                wheel_x: w.dx as f64,
                                                wheel_y: w.dy as f64,
                                                high_precision: false,
                                                relative: false,
                                            },
                                        )),
                                    });
                                }
                                None => {}
                            }
                        }
                    }
                    Err(e) => {
                        debug!("rustdesk input: peer disconnected: {e}");
                        break;
                    }
                }
            }
        }
    }

    // Dropping `source` automatically releases any held keys in `input/mod.rs`.
    info!("rustdesk input: session stopped");
}

async fn handle_client(conn: SeqpacketConn, shutdown: CancellationToken) {
    let mut buf = [0u8; 4096];
    loop {
        let up = tokio::select! {
            _ = shutdown.cancelled() => return,
            res = conn.recv_up(&mut buf) => match res {
                Ok(u) => u,
                Err(_) => return,
            }
        };
        match up.union {
            Some(rd::up::Union::RequestVideoInputState(_)) => {
                let st = to_rd_input_state(&video::input_state());
                let _ = conn
                    .send_down(&rd::Down {
                        union: Some(rd::down::Union::VideoInputState(st)),
                    })
                    .await;
            }
            Some(rd::up::Union::SubscribeVideo(sub)) => {
                run_video_session(conn, sub, shutdown).await;
                return;
            }
            Some(rd::up::Union::SubscribeAudio(_)) => {
                run_audio_session(conn, shutdown).await;
                return;
            }
            Some(rd::up::Union::OpenInput(_)) => {
                run_input_session(conn, shutdown).await;
                return;
            }
            _ => {}
        }
    }
}

/// Run the RustDesk external media/input `SOCK_SEQPACKET` server.
pub async fn run_backend(socket_path: PathBuf, shutdown: CancellationToken) -> eyre::Result<()> {
    let listener = SeqpacketListener::bind(&socket_path)?;
    info!(
        "rustdesk backend: SOCK_SEQPACKET server listening at {}",
        socket_path.display()
    );

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            res = listener.accept() => {
                match res {
                    Ok(conn) => {
                        let s = shutdown.clone();
                        tokio::spawn(async move {
                            handle_client(conn, s).await;
                        });
                    }
                    Err(e) => warn!("rustdesk backend: accept error: {e}"),
                }
            }
        }
    }

    Ok(())
}
