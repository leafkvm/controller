// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::fs::OpenOptions;
use std::future::Future;
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use log::{info, trace, warn};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::{kernel, TransmitFlags};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("backend reports a zero-byte device")]
    ZeroSize,
    #[error("invalid NBD request magic {0:#x}")]
    BadRequestMagic(u32),
    #[error("unsupported NBD request type {0}")]
    BadRequestType(u16),
    #[error("NBD task panicked: {0}")]
    Join(#[from] tokio::task::JoinError),
}

pub type Result<T> = std::result::Result<T, Error>;

fn io_ctx(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
    move |source| Error::Io {
        context: context.into(),
        source,
    }
}

/// The data source behind an exported device. The kernel's requests are
/// served one at a time, in order.
///
/// The session exports the device read-only: `WRITE` requests are
/// answered with `EROFS` without consulting the backend.
pub trait BlockBackend: Send + 'static {
    /// Total size of the exported device in bytes.
    fn size(&self) -> u64;

    /// Read `len` bytes at byte `offset`. Requests are bounds-checked
    /// against [`size`](Self::size) before this is called. An error is
    /// answered on the wire with its raw OS errno when it carries one,
    /// `EIO` otherwise; the session keeps serving.
    fn read(
        &mut self,
        offset: u64,
        len: u32,
    ) -> impl Future<Output = std::io::Result<Vec<u8>>> + Send;
}

#[derive(Debug, Clone, Copy)]
pub struct NbdOptions {
    /// Block size handed to the kernel with `NBD_SET_BLKSIZE`. The
    /// device size is rounded up to whole blocks.
    pub block_size: u64,
    /// Kernel request timeout in seconds.
    pub timeout_secs: u32,
}

impl Default for NbdOptions {
    fn default() -> Self {
        NbdOptions {
            block_size: 1024,
            timeout_secs: 10,
        }
    }
}

/// One attached NBD device, serving until [`shutdown`](Self::shutdown).
pub struct NbdSession {
    device: PathBuf,
    size: u64,
    cancel: CancellationToken,
    worker: JoinHandle<Result<()>>,
    kernel_task: JoinHandle<Result<()>>,
    nbd_file: Arc<std::fs::File>,
    /// Keeps the kernel's end of the socketpair open for the lifetime of
    /// the session.
    _kernel_stream: StdUnixStream,
}

impl NbdSession {
    /// Configure `device` (an `/dev/nbdX` path) to be served by
    /// `backend` and start the server loop.
    pub async fn start<B: BlockBackend>(
        device: impl Into<PathBuf>,
        backend: B,
        options: NbdOptions,
    ) -> Result<Self> {
        let device = device.into();
        let size = backend.size();
        if size == 0 {
            return Err(Error::ZeroSize);
        }

        let (kernel_stream, user_stream) =
            UnixStream::pair().map_err(io_ctx("failed to create socket pair"))?;
        let kernel_stream = kernel_stream
            .into_std()
            .map_err(io_ctx("failed to convert kernel socket"))?;
        kernel_stream
            .set_nonblocking(false)
            .map_err(io_ctx("failed to configure kernel socket"))?;

        let file = Arc::new(
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&device)
                .map_err(io_ctx(format!(
                    "failed to open {} (is the nbd kernel module loaded?)",
                    device.display()
                )))?,
        );

        // Drop any pages the kernel's block-device cache may still be
        // holding from a previous NBD session. Without this, the device
        // keeps the same identity across reconnects and reads can return
        // cached blocks from the prior backend, even after we re-bind it.
        flush_bdev_buffers(&file).map_err(io_ctx("failed to flush block device buffers"))?;

        kernel::set_blksize(&file, options.block_size)
            .map_err(io_ctx("failed to set block size"))?;
        kernel::set_size_blocks(&file, size.div_ceil(options.block_size))
            .map_err(io_ctx("failed to set device size"))?;
        kernel::set_flags(
            &file,
            TransmitFlags::HAS_FLAGS | TransmitFlags::SEND_FUA | TransmitFlags::READ_ONLY,
        )
        .map_err(io_ctx("failed to set NBD flags"))?;
        kernel::set_timeout(&file, options.timeout_secs)
            .map_err(io_ctx("failed to set timeout"))?;
        kernel::set_sock(&file, kernel_stream.as_raw_fd())
            .map_err(io_ctx("failed to bind socket to NBD device"))?;

        let cancel = CancellationToken::new();
        let kernel_file = file.clone();
        let kernel_task = tokio::task::spawn_blocking(move || {
            kernel::do_it(&kernel_file).map_err(io_ctx("NBD do_it failed"))
        });
        let worker = tokio::spawn(serve(user_stream, backend, size, cancel.clone()));

        info!("NBD session started on {}", device.display());
        Ok(Self {
            device,
            size,
            cancel,
            worker,
            kernel_task,
            nbd_file: file,
            _kernel_stream: kernel_stream,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn device_path(&self) -> &Path {
        &self.device
    }

    /// Wait until the kernel has picked up the device's size — until
    /// then the block device still looks empty to openers. Gives up
    /// after ten seconds.
    pub async fn wait_ready(&self) -> Result<()> {
        let name = self
            .device
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io_ctx("invalid device path")(ErrorKind::InvalidInput.into()))?;
        let sys_size = format!("/sys/block/{name}/size");
        for _ in 0..100 {
            let content = tokio::fs::read(&sys_size)
                .await
                .map_err(io_ctx(format!("failed to read {sys_size}")))?;
            if content.trim_ascii() != b"0" {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(io_ctx(
            "timed out waiting for the NBD device to report its size",
        )(ErrorKind::TimedOut.into()))
    }

    /// Detach the device and stop the server loop.
    pub async fn shutdown(self) -> Result<()> {
        self.cancel.cancel();
        if let Err(e) = kernel::disconnect(&self.nbd_file) {
            warn!("failed to disconnect NBD device: {}", e);
        }
        self.worker.await??;
        // Must clear the socket, or do_it never returns.
        if let Err(e) = kernel::clear_sock(&self.nbd_file) {
            warn!("failed to clear NBD socket: {}", e);
        }
        self.kernel_task.await??;
        info!("NBD session on {} stopped", self.device.display());
        Ok(())
    }
}

/// BLKFLSBUF — drop the kernel page cache held against this block device.
/// See <linux/fs.h>: `#define BLKFLSBUF _IO(0x12, 97)`.
const BLKFLSBUF: libc::c_ulong = 0x1261;

fn flush_bdev_buffers(file: &std::fs::File) -> std::io::Result<()> {
    let ret = unsafe { libc::ioctl(file.as_raw_fd(), BLKFLSBUF, 0) };
    if ret < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// ---- Transmission phase -----------------------------------------------------

const NBD_REQUEST_MAGIC: u32 = 0x2560_9513;
const NBD_SIMPLE_REPLY_MAGIC: u32 = 0x6744_6698;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Read,
    Write,
    Disconnect,
    /// A type the protocol defines but this session does not serve
    /// (flush, trim, cache, write-zeroes, block-status, resize).
    Unsupported,
}

impl RequestKind {
    fn parse(typ: u16) -> Result<Self> {
        match typ {
            0 => Ok(Self::Read),
            1 => Ok(Self::Write),
            2 => Ok(Self::Disconnect),
            3..=8 => Ok(Self::Unsupported),
            _ => Err(Error::BadRequestType(typ)),
        }
    }
}

#[derive(Debug)]
struct Request {
    kind: RequestKind,
    cookie: u64,
    offset: u64,
    len: u32,
}

async fn serve<B: BlockBackend>(
    mut stream: UnixStream,
    mut backend: B,
    size: u64,
    cancel: CancellationToken,
) -> Result<()> {
    let status: Result<()> = async {
        loop {
            let request = tokio::select! {
                _ = cancel.cancelled() => break Ok(()),
                req = read_request(&mut stream) => req?,
            };
            let Some(request) = request else {
                break Ok(()); // kernel closed its end
            };
            trace!("NBD request: {:?}", request);

            match request.kind {
                RequestKind::Read => {
                    handle_read(&mut stream, &mut backend, &request, size).await?;
                }
                RequestKind::Write => {
                    discard_payload(&mut stream, request.len as usize).await?;
                    send_reply(&mut stream, request.cookie, libc::EROFS as u32, &[]).await?;
                }
                RequestKind::Disconnect => break Ok(()),
                RequestKind::Unsupported => {
                    send_reply(&mut stream, request.cookie, libc::ENOTSUP as u32, &[]).await?;
                }
            }
        }
    }
    .await;

    if let Err(e) = &status {
        warn!("error handling NBD request: {}", e);
    }
    info!("NBD worker exiting");
    status
}

/// Read the next request header; None on a cleanly closed socket.
async fn read_request(stream: &mut UnixStream) -> Result<Option<Request>> {
    let mut header = [0u8; 28];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof || e.kind() == ErrorKind::BrokenPipe => {
            return Ok(None)
        }
        Err(e) => return Err(io_ctx("failed to read NBD request header")(e)),
    }

    let magic = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    if magic != NBD_REQUEST_MAGIC {
        return Err(Error::BadRequestMagic(magic));
    }
    let typ = u16::from_be_bytes([header[6], header[7]]);
    Ok(Some(Request {
        kind: RequestKind::parse(typ)?,
        cookie: u64::from_be_bytes(header[8..16].try_into().unwrap()),
        offset: u64::from_be_bytes(header[16..24].try_into().unwrap()),
        len: u32::from_be_bytes(header[24..28].try_into().unwrap()),
    }))
}

async fn discard_payload(stream: &mut UnixStream, mut len: usize) -> Result<()> {
    let mut buf = [0u8; 4096];
    while len > 0 {
        let chunk = len.min(buf.len());
        stream
            .read_exact(&mut buf[..chunk])
            .await
            .map_err(io_ctx("failed to discard payload"))?;
        len -= chunk;
    }
    Ok(())
}

async fn handle_read<B: BlockBackend>(
    stream: &mut UnixStream,
    backend: &mut B,
    request: &Request,
    size: u64,
) -> Result<()> {
    if request.len == 0 {
        return send_reply(stream, request.cookie, 0, &[]).await;
    }
    let req_len = request.len as u64;
    if request.offset >= size || request.offset + req_len > size {
        warn!(
            "read request out of bounds: offset={}, len={}, device size={}",
            request.offset, req_len, size
        );
        return send_reply(stream, request.cookie, libc::EINVAL as u32, &[]).await;
    }

    match backend.read(request.offset, request.len).await {
        Ok(body) if body.len() == request.len as usize => {
            send_reply(stream, request.cookie, 0, &body).await
        }
        Ok(body) => {
            warn!(
                "backend returned {} bytes for a {}-byte read",
                body.len(),
                request.len
            );
            send_reply(stream, request.cookie, libc::EIO as u32, &[]).await
        }
        Err(e) => {
            warn!("backend read failed: {}", e);
            let errno = e.raw_os_error().unwrap_or(libc::EIO) as u32;
            send_reply(stream, request.cookie, errno, &[]).await
        }
    }
}

async fn send_reply(stream: &mut UnixStream, cookie: u64, error: u32, data: &[u8]) -> Result<()> {
    trace!(
        "sending NBD reply: cookie={}, error={}, data_len={}",
        cookie,
        error,
        data.len()
    );
    let mut header = [0u8; 16];
    header[..4].copy_from_slice(&NBD_SIMPLE_REPLY_MAGIC.to_be_bytes());
    header[4..8].copy_from_slice(&error.to_be_bytes());
    header[8..16].copy_from_slice(&cookie.to_be_bytes());
    stream
        .write_all(&header)
        .await
        .map_err(io_ctx("failed to send NBD reply header"))?;
    if !data.is_empty() {
        stream
            .write_all(data)
            .await
            .map_err(io_ctx("failed to send NBD reply payload"))?;
    }
    Ok(())
}
