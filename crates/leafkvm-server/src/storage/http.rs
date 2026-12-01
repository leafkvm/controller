// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTP-backed virtual media: an NBD device (tiny-nbd) whose reads are
//! served with HTTP range requests against a remote image, through a
//! read cache (`http_cache.rs`).

use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use color_eyre::eyre::{self, eyre, WrapErr as _};
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, RANGE, SET_COOKIE,
    USER_AGENT,
};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use tiny_nbd::{NbdOptions, NbdSession};
use tracing::{info, warn};

use super::http_cache::{self, CachedBackend, Fetch, HttpMediaStats, Run};
use crate::utils::download::HTTP_USER_AGENT;

const HTTP_NBD_DEVICE: &str = "/dev/nbd0";

/// The live session's cache figures (`virtual_media_stats.http`); one session
/// at a time.
static STATS: Mutex<Option<Arc<HttpMediaStats>>> = Mutex::new(None);

pub(super) fn stats() -> Option<Arc<HttpMediaStats>> {
    STATS.lock().unwrap().clone()
}

pub(super) struct HttpMountSession {
    url: Url,
    session: NbdSession,
    stats: Arc<HttpMediaStats>,
}

impl HttpMountSession {
    pub(super) async fn start(url: Url, cache_mib: Option<u32>) -> eyre::Result<Self> {
        let client = build_http_client()?;
        let (size, target) = resolve(&client, &url).await?;
        if size == 0 {
            return Err(eyre!("remote image size is zero bytes"));
        }
        if target.url != url {
            info!("HTTP virtual media {url} redirects to {}", target.url);
        }

        let fetch = HttpFetch {
            client,
            origin: url.clone(),
            target: RwLock::new(target),
            resolving: tokio::sync::Mutex::new(()),
            size,
        };
        let budget = http_cache::budget_bytes(cache_mib);
        info!("HTTP virtual media cache: {} MiB", budget >> 20);
        let mut cache = CachedBackend::new(fetch, size, budget);
        cache.warm_up();
        let stats = cache.stats();
        let session = NbdSession::start(HTTP_NBD_DEVICE, cache, NbdOptions::default())
            .await
            .wrap_err("failed to start NBD session (is the nbd kernel module loaded?)")?;
        // Wait for the kernel to pick up the device size, so the
        // mass-storage function sees a non-empty block device.
        if let Err(e) = session.wait_ready().await {
            let _ = session.shutdown().await;
            return Err(e).wrap_err("HTTP virtual media device did not become ready");
        }

        info!(
            "HTTP virtual media session started on {} for {url}",
            session.device_path().display()
        );
        // A mount replaces an ejected session before shutting it down.
        *STATS.lock().unwrap() = Some(stats.clone());
        Ok(Self {
            url,
            session,
            stats,
        })
    }

    pub(super) fn size(&self) -> u64 {
        self.session.size()
    }

    /// `files::image::inspect` of the remote image, read through the NBD
    /// device; best-effort.
    pub(super) async fn inspect(&self) -> Option<crate::files::image::ImageInfo> {
        let device = self.device_path().to_owned();
        tokio::task::spawn_blocking(move || {
            crate::files::image::inspect(&std::fs::File::open(device).ok()?)
        })
        .await
        .ok()
        .flatten()
    }

    pub(super) fn device_path(&self) -> &Path {
        self.session.device_path()
    }

    pub(super) async fn shutdown(self) -> eyre::Result<()> {
        {
            let mut current = STATS.lock().unwrap();
            if current
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &self.stats))
            {
                *current = None;
            }
        }
        self.session
            .shutdown()
            .await
            .wrap_err("failed to shut down NBD session")?;
        info!("HTTP virtual media session for {} stopped", self.url);
        Ok(())
    }
}

struct HttpFetch {
    client: Client,
    origin: Url,
    /// Where `origin` redirects to (or `origin` itself), resolved once so
    /// range requests don't pay the redirect each time.
    target: RwLock<Target>,
    /// Serializes resolving `origin` again between concurrent fetches.
    resolving: tokio::sync::Mutex<()>,
    size: u64,
}

impl Fetch for HttpFetch {
    async fn fetch(&self, run: &Run) -> Result<(), String> {
        let target = self.target.read().unwrap().clone();
        match self.fetch_from(&target, run).await {
            // A redirect target can be a signed URL that expires (GitHub
            // release assets, some CDNs), a session cookie can expire:
            // resolve the origin again, once.
            // Only before any byte arrived; a body that broke off fails
            // the run, which the cache fetches once more.
            Err(e)
                if (target.url != self.origin || target.cookie.is_some())
                    && run.received() == 0 =>
            {
                let target = self.resolve_again(&target, &e).await?;
                self.fetch_from(&target, run).await
            }
            result => result,
        }
    }
}

impl HttpFetch {
    /// A fresh target after `failed` failed with `e`: resolved again, or
    /// the one a concurrent fetch resolved meanwhile.
    async fn resolve_again(&self, failed: &Target, e: &str) -> Result<Target, String> {
        let _resolving = self.resolving.lock().await;
        let current = self.target.read().unwrap().clone();
        if current != *failed {
            return Ok(current);
        }
        warn!(
            "reading {} failed ({e}), resolving {} again",
            failed.url, self.origin
        );
        let (size, target) = resolve(&self.client, &self.origin)
            .await
            .map_err(|e| format!("{e:#}"))?;
        if size != self.size {
            return Err(format!(
                "remote image changed size from {} to {size} bytes",
                self.size
            ));
        }
        *self.target.write().unwrap() = target.clone();
        Ok(target)
    }

    async fn fetch_from(&self, target: &Target, run: &Run) -> Result<(), String> {
        let (offset, len) = (run.start(), run.len());
        let end = offset + len as u64 - 1;
        let mut response = target
            .request(self.client.get(target.url.clone()))
            .header(RANGE, format!("bytes={offset}-{end}"))
            .send()
            .await
            .map_err(fetch_error("failed to fetch HTTP range"))?;
        run.headers_received();

        // An expired share session redirects to its HTML page.
        if is_html(&response) {
            return Err(format!(
                "HTTP range request answered with an HTML page ({} from {}), not image bytes",
                response.status(),
                response.url()
            ));
        }
        if !(response.status() == StatusCode::PARTIAL_CONTENT
            || response.status() == StatusCode::OK)
        {
            return Err(format!(
                "HTTP range request failed with status {}",
                response.status()
            ));
        }
        // A 200 that ignored the range is the whole image.
        if let Some(body) = response.content_length().filter(|&n| n > len as u64) {
            return Err(format!(
                "HTTP range response of {body} bytes for {len} requested ({})",
                response.status()
            ));
        }

        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(fetch_error("failed to read HTTP range body"))?
        {
            run.push(&chunk)?;
        }
        Ok(())
    }
}

fn fetch_error(context: &'static str) -> impl FnOnce(reqwest::Error) -> String {
    move |e| format!("{context}: {e}")
}

fn build_http_client() -> eyre::Result<Client> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(HTTP_USER_AGENT));
    Client::builder()
        .default_headers(headers)
        .pool_max_idle_per_host(http_cache::CONCURRENT_FETCHES)
        .build()
        .wrap_err("failed to build HTTP client")
}

/// Where range requests go: the URL after redirects, and the session
/// cookie it needs, if any.
#[derive(Clone, PartialEq)]
pub(crate) struct Target {
    url: Url,
    cookie: Option<Cookie>,
}

/// A `Cookie` request header, sent only to the origin of the URL that set it.
#[derive(Clone, PartialEq)]
struct Cookie {
    from: Url,
    header: HeaderValue,
}

impl Target {
    fn request(&self, request: RequestBuilder) -> RequestBuilder {
        with_cookie(request, self.cookie.as_ref(), &self.url)
    }

    /// The `Cookie` header to send to `url`, if it is the cookie's origin.
    pub(crate) fn cookie_for(&self, url: &Url) -> Option<HeaderValue> {
        self.cookie.as_ref()?.for_url(url).cloned()
    }
}

impl Cookie {
    fn for_url(&self, url: &Url) -> Option<&HeaderValue> {
        (self.from.origin() == url.origin()).then_some(&self.header)
    }
}

fn with_cookie(request: RequestBuilder, cookie: Option<&Cookie>, url: &Url) -> RequestBuilder {
    match cookie.and_then(|c| c.for_url(url)) {
        Some(header) => request.header(COOKIE, header.clone()),
        None => request,
    }
}

fn is_html(response: &Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("text/html"))
}

/// The `name=value` pairs of `Set-Cookie` header values (attributes
/// dropped; a later cookie of the same name replaces an earlier one).
fn cookie_pairs<'a>(set_cookies: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut pairs: Vec<&str> = Vec::new();
    for pair in set_cookies {
        let pair = pair.split(';').next().unwrap_or_default().trim();
        let Some((name, _)) = pair.split_once('=').filter(|(n, _)| !n.trim().is_empty()) else {
            continue;
        };
        pairs.retain(|p| p.split('=').next() != Some(name));
        pairs.push(pair);
    }
    pairs
}

fn set_cookies(response: &Response) -> impl Iterator<Item = &str> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
}

/// The image's size, and where it is served from. A share link that
/// redirects to an HTML page (Synology "fsdownload" → "sharing") serves the
/// file only with the session cookie that page sets: get it and retry.
pub(crate) async fn resolve(client: &Client, url: &Url) -> eyre::Result<(u64, Target)> {
    let head = client
        .head(url.clone())
        .send()
        .await
        .wrap_err("failed to query remote image size")?;
    if !is_html(&head) || head.url() == url || head.url().origin() != url.origin() {
        return resolve_with(client, url, head, None).await;
    }

    let page = head.url().clone();
    let mut pairs: Vec<String> = cookie_pairs(set_cookies(&head))
        .into_iter()
        .map(Into::into)
        .collect();
    if pairs.is_empty() {
        // Not every server sets cookies on HEAD.
        let get = client
            .get(page.clone())
            .send()
            .await
            .wrap_err_with(|| format!("failed to load {page}"))?;
        pairs = cookie_pairs(set_cookies(&get))
            .into_iter()
            .map(Into::into)
            .collect();
    }
    if pairs.is_empty() {
        return Err(eyre!(
            "{url} redirects to the HTML page {page} instead of serving an image"
        ));
    }
    let names: Vec<&str> = pairs.iter().filter_map(|p| p.split('=').next()).collect();
    info!(
        "{url} redirects to the page {page}, retrying with its cookies {}",
        names.join(", ")
    );
    let cookie = Cookie {
        from: page.clone(),
        header: HeaderValue::from_str(&pairs.join("; "))
            .wrap_err_with(|| format!("invalid cookie from {page}"))?,
    };
    let head = with_cookie(client.head(url.clone()), Some(&cookie), url)
        .send()
        .await
        .wrap_err("failed to query remote image size")?;
    if is_html(&head) {
        return Err(eyre!(
            "{url} serves an HTML page ({}) even with the cookies of {page}",
            head.url()
        ));
    }
    resolve_with(client, url, head, Some(cookie)).await
}

async fn resolve_with(
    client: &Client,
    url: &Url,
    head: Response,
    cookie: Option<Cookie>,
) -> eyre::Result<(u64, Target)> {
    let target = |url: &Url| Target {
        url: url.clone(),
        cookie: cookie.clone(),
    };
    if !head.status().is_success() {
        return Err(eyre!("HEAD request failed with status {}", head.status()));
    }

    let advertises_ranges = head
        .headers()
        .get(ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("bytes"))
        .unwrap_or(false);

    if advertises_ranges {
        let len = head
            .headers()
            .get(CONTENT_LENGTH)
            .ok_or_else(|| eyre!("remote image is missing content-length header"))?
            .to_str()
            .wrap_err("invalid content-length header")?
            .parse::<u64>()
            .wrap_err("failed to parse content-length header")?;
        return Ok((len, target(head.url())));
    }

    // Some servers (CDNs, reverse proxies) don't advertise Accept-Ranges on
    // HEAD but support Range: on GET. Probe with a 1-byte range request and
    // read the total size out of the Content-Range header.
    let probe = with_cookie(client.get(url.clone()), cookie.as_ref(), url)
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .wrap_err("failed to probe remote server for range support")?;
    if probe.status() != StatusCode::PARTIAL_CONTENT {
        return Err(eyre!(
            "remote server does not support byte-range requests (HEAD lacked Accept-Ranges and GET range probe returned {})",
            probe.status()
        ));
    }
    let content_range = probe
        .headers()
        .get("content-range")
        .ok_or_else(|| eyre!("range probe response is missing content-range header"))?
        .to_str()
        .wrap_err("invalid content-range header")?;
    let total = content_range
        .rsplit('/')
        .next()
        .ok_or_else(|| eyre!("invalid content-range format: {content_range}"))?;
    let size = total
        .parse::<u64>()
        .wrap_err_with(|| format!("failed to parse content-range total: {content_range}"))?;
    Ok((size, target(probe.url())))
}
