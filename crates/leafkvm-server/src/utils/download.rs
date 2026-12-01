// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Resumable HTTP downloads, shared by the file store's URL downloads,
//! OTA and the VPN installer: Range resumes guarded by If-Range, retries
//! with backoff, a stall timeout, and progress (with a speed) as the
//! wire's TransferProgress.

use std::collections::VecDeque;
use std::ffi::CStr;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, eyre, WrapErr as _};
use futures_util::StreamExt as _;
use leafkvm_common::proto;
use reqwest::header::{
    HeaderMap, HeaderValue, CONTENT_RANGE, CONTENT_TYPE, COOKIE, ETAG, IF_RANGE, LAST_MODIFIED,
    RANGE, USER_AGENT,
};
use reqwest::{Client, StatusCode, Url};
use tokio::io::{AsyncWriteExt as _, BufWriter};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// Progress pushes go to every client: a progress bar needs no more.
const PUSH_EVERY: Duration = Duration::from_millis(500);
const SPEED_WINDOW: Duration = Duration::from_secs(4);
/// A connection that sends nothing for this long is retried.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Failed attempts in a row, with nothing received, before giving up.
const MAX_RETRIES: u32 = 8;
const WRITE_BUFFER: usize = 1 << 20;

/// Some mirrors answer range requests differently for unknown agents.
pub const HTTP_USER_AGENT: &str = "curl/8.7.1";

/// What the content in a sink was fetched under, kept with the file so
/// a later run resumes only onto the same remote file.
pub const VALIDATOR_XATTR: &CStr = c"user.leafkvm.download_validator";

// ---- Sinks -------------------------------------------------------------------

/// Where a download's bytes go: appended at the end, which is the resume
/// point.
pub trait Sink {
    async fn write(&mut self, chunk: &[u8]) -> std::io::Result<()>;
    async fn flush(&mut self) -> std::io::Result<()>;
    /// Drop everything written: the remote file changed.
    async fn restart(&mut self) -> std::io::Result<()>;
    /// Record the validator the content is being fetched under.
    fn set_validator(&mut self, validator: Option<&str>);
}

pub struct FileSink {
    out: BufWriter<tokio::fs::File>,
}

impl FileSink {
    /// Open `path` to continue it (created if missing): its length and
    /// validator, for [`Fetch`].
    #[cfg_attr(not(feature = "device"), allow(dead_code))]
    pub async fn resume(path: &Path) -> std::io::Result<(Self, u64, Option<String>)> {
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await?;
        let len = file.metadata().await?.len();
        let validator = get_xattr(&file, VALIDATOR_XATTR);
        Ok((Self::new(file), len, validator))
    }

    pub async fn create(path: &Path) -> std::io::Result<Self> {
        let file = tokio::fs::File::create(path).await?;
        remove_xattr(&file, VALIDATOR_XATTR);
        Ok(Self::new(file))
    }

    pub fn new(file: tokio::fs::File) -> Self {
        Self {
            out: BufWriter::with_capacity(WRITE_BUFFER, file),
        }
    }
}

impl Sink for FileSink {
    async fn write(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.out.write_all(chunk).await
    }

    async fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush().await
    }

    async fn restart(&mut self) -> std::io::Result<()> {
        self.out.flush().await?;
        // Appends land at the new end.
        self.out.get_ref().set_len(0).await
    }

    fn set_validator(&mut self, validator: Option<&str>) {
        let file = self.out.get_ref();
        match validator {
            Some(validator) => {
                if let Err(e) = set_xattr(file, VALIDATOR_XATTR, validator) {
                    warn!("cannot record the download validator: {e}");
                }
            }
            None => remove_xattr(file, VALIDATOR_XATTR),
        }
    }
}

// ---- The transfer ------------------------------------------------------------

pub fn client() -> eyre::Result<Client> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(HTTP_USER_AGENT));
    Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(20))
        .build()
        .wrap_err("failed to build HTTP client")
}

pub struct Fetch<'a> {
    pub client: &'a Client,
    /// Asked for on every attempt, so redirects are followed afresh (a
    /// signed redirect target can expire).
    pub url: &'a Url,
    /// A `Cookie` header for `url` (a share page's session); with one, an
    /// HTML answer means the session expired.
    pub cookie: Option<HeaderValue>,
    /// Bytes the sink holds already, and the validator they were fetched
    /// under.
    pub received: u64,
    pub validator: Option<String>,
    /// The size when known up front; the server must agree.
    pub size: Option<u64>,
}

enum Step {
    Retry(eyre::Report),
    Fatal(eyre::Report),
    /// A ranged request got the whole file: it changed on the server (or
    /// the server ignores ranges).
    Changed,
}

/// Download into `sink` until complete, cancelled or given up; returns
/// the size. `progress` sees every update. The sink is flushed in every
/// case, so what arrived stays.
pub async fn run(
    fetch: Fetch<'_>,
    sink: &mut impl Sink,
    cancel: &CancellationToken,
    mut progress: impl FnMut(&proto::TransferProgress),
) -> eyre::Result<u64> {
    let mut job = Job {
        client: fetch.client,
        url: fetch.url,
        cookie: fetch.cookie,
        validator: fetch.validator,
        state: proto::TransferProgress {
            received: fetch.received,
            total: fetch.size,
            ..Default::default()
        },
        meter: Meter::new(fetch.received),
    };
    if job.state.received > 0 {
        info!("resuming {} at byte {}", job.url, job.state.received);
    }
    progress(&job.state);
    let result = job.run(sink, cancel, &mut progress).await;
    let flushed = sink.flush().await;
    result?;
    flushed.wrap_err("cannot write the file")?;
    Ok(job.state.received)
}

struct Job<'a> {
    client: &'a Client,
    url: &'a Url,
    cookie: Option<HeaderValue>,
    validator: Option<String>,
    state: proto::TransferProgress,
    meter: Meter,
}

impl Job<'_> {
    fn done(&self) -> bool {
        self.state.total == Some(self.state.received)
    }

    async fn run(
        &mut self,
        sink: &mut impl Sink,
        cancel: &CancellationToken,
        progress: &mut impl FnMut(&proto::TransferProgress),
    ) -> eyre::Result<()> {
        let mut failures = 0;
        let mut started_over = false;
        while !self.done() {
            let before = self.state.received;
            let attempt = tokio::select! {
                _ = cancel.cancelled() => return Err(eyre!("cancelled")),
                attempt = self.fetch(sink, progress) => attempt,
            };
            let e = match attempt {
                Ok(()) if self.done() => break,
                // No size to go by: the body ended cleanly, so that's all.
                Ok(()) if self.state.total.is_none() => {
                    self.state.total = Some(self.state.received);
                    break;
                }
                Ok(()) => eyre!("the connection closed early"),
                Err(Step::Fatal(e)) => return Err(e),
                Err(Step::Changed) if started_over => {
                    return Err(eyre!("the server keeps sending a different file"))
                }
                Err(Step::Changed) => {
                    info!("{} changed on the server; starting over", self.url);
                    started_over = true;
                    self.validator = None;
                    sink.set_validator(None);
                    sink.restart().await.wrap_err("cannot write the file")?;
                    self.state.received = 0;
                    self.meter = Meter::new(0);
                    continue;
                }
                Err(Step::Retry(e)) => e,
            };
            if self.state.received > before {
                failures = 0;
            }
            failures += 1;
            if failures > MAX_RETRIES {
                return Err(e);
            }
            let wait = Duration::from_secs(1 << (failures - 1).min(5));
            warn!(
                "download of {} failed ({e:#}), retrying in {wait:?}",
                self.url
            );
            self.state.bytes_per_second = 0;
            self.state.retrying = Some(format!("{e:#}"));
            progress(&self.state);
            tokio::select! {
                _ = cancel.cancelled() => return Err(eyre!("cancelled")),
                _ = tokio::time::sleep(wait) => {}
            }
            self.meter = Meter::new(self.state.received);
        }
        self.state.bytes_per_second = 0;
        self.state.retrying = None;
        progress(&self.state);
        Ok(())
    }

    async fn fetch(
        &mut self,
        sink: &mut impl Sink,
        progress: &mut impl FnMut(&proto::TransferProgress),
    ) -> Result<(), Step> {
        let received = self.state.received;
        let mut request = self.client.get(self.url.clone());
        if let Some(cookie) = &self.cookie {
            request = request.header(COOKIE, cookie);
        }
        if received > 0 {
            request = request.header(RANGE, format!("bytes={received}-"));
            if let Some(validator) = &self.validator {
                request = request.header(IF_RANGE, validator);
            }
        }
        let response = request
            .send()
            .await
            .map_err(|e| Step::Retry(eyre!(e).wrap_err("request failed")))?;
        let html = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/html"));
        if self.cookie.is_some() && html {
            return Err(Step::Fatal(eyre!(
                "the server answered with an HTML page ({}), not the file: the share session expired",
                response.url()
            )));
        }
        let size = match response.status() {
            StatusCode::PARTIAL_CONTENT if received > 0 => {
                let range = response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                match parse_content_range(range) {
                    Some((start, total)) if start == received => Some(total),
                    _ => {
                        return Err(Step::Fatal(eyre!(
                            "the server sent the wrong range ({range:?})"
                        )))
                    }
                }
            }
            StatusCode::OK if received == 0 => response.content_length(),
            // If-Range did not match, or the server ignores ranges.
            StatusCode::OK => return Err(Step::Changed),
            s if s == StatusCode::REQUEST_TIMEOUT
                || s == StatusCode::TOO_MANY_REQUESTS
                || s.is_server_error() =>
            {
                return Err(Step::Retry(eyre!("HTTP {s}")))
            }
            s => return Err(Step::Fatal(eyre!("HTTP {s}"))),
        };
        match (self.state.total, size) {
            (Some(expected), Some(size)) if expected != size => {
                return Err(Step::Fatal(eyre!(
                    "the remote file is {size} bytes, not {expected}"
                )))
            }
            (None, Some(size)) => self.state.total = Some(size),
            _ => {}
        }
        if self.validator.is_none() {
            self.validator = validator_of(response.headers());
            sink.set_validator(self.validator.as_deref());
        }
        self.state.retrying = None;
        progress(&self.state);

        let mut body = response.bytes_stream();
        loop {
            let chunk = match tokio::time::timeout(STALL_TIMEOUT, body.next()).await {
                Err(_) => return Err(Step::Retry(eyre!("the server stopped sending"))),
                Ok(None) => return Ok(()),
                Ok(Some(Err(e))) => return Err(Step::Retry(eyre!(e).wrap_err("connection lost"))),
                Ok(Some(Ok(chunk))) => chunk,
            };
            let received = self.state.received + chunk.len() as u64;
            if self.state.total.is_some_and(|total| received > total) {
                return Err(Step::Fatal(eyre!(
                    "the server sent more than the file's size"
                )));
            }
            sink.write(&chunk)
                .await
                .map_err(|e| Step::Fatal(eyre!(e).wrap_err("cannot write the file")))?;
            self.state.received = received;
            if let Some(speed) = self.meter.tick(received) {
                self.state.bytes_per_second = speed;
                progress(&self.state);
            }
        }
    }
}

/// Rate-limits progress pushes and averages the speed over them.
struct Meter {
    samples: VecDeque<(Instant, u64)>,
    last_push: Instant,
}

impl Meter {
    fn new(received: u64) -> Self {
        let now = Instant::now();
        Self {
            samples: VecDeque::from([(now, received)]),
            last_push: now,
        }
    }

    fn tick(&mut self, received: u64) -> Option<u64> {
        let now = Instant::now();
        if now - self.last_push < PUSH_EVERY {
            return None;
        }
        self.last_push = now;
        self.samples.push_back((now, received));
        while self.samples.len() > 2 && now - self.samples[1].0 >= SPEED_WINDOW {
            self.samples.pop_front();
        }
        let (since, from) = self.samples[0];
        let seconds = (now - since).as_secs_f64();
        Some(((received - from) as f64 / seconds) as u64)
    }
}

/// `bytes <start>-<end>/<total>` -> (start, total).
fn parse_content_range(value: &str) -> Option<(u64, u64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    Some((start.parse().ok()?, total.parse().ok()?))
}

/// What If-Range may carry: a strong ETag, else Last-Modified.
fn validator_of(headers: &HeaderMap) -> Option<String> {
    let header = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    header(ETAG)
        .filter(|etag| !etag.starts_with("W/"))
        .or_else(|| header(LAST_MODIFIED))
        .map(str::to_string)
}

// ---- Xattrs ------------------------------------------------------------------

pub fn set_xattr(file: &impl AsRawFd, name: &CStr, value: &str) -> std::io::Result<()> {
    // SAFETY: a NUL-terminated name and a buffer of the given length.
    let rc = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    match rc {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

pub fn get_xattr(file: &impl AsRawFd, name: &CStr) -> Option<String> {
    let mut buf = vec![0u8; 4096];
    // SAFETY: a NUL-terminated name and a buffer of the given length.
    let len = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    buf.truncate(usize::try_from(len).ok()?);
    String::from_utf8(buf).ok()
}

pub fn remove_xattr(file: &impl AsRawFd, name: &CStr) {
    // SAFETY: a NUL-terminated name on a live fd.
    unsafe { libc::fremovexattr(file.as_raw_fd(), name.as_ptr()) };
}
