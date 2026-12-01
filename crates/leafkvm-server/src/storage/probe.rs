// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! probe_mirrors: which copies of one image (a catalog URL and its
//! mirrors) answer best from the device, before one is mounted.
//!
//! Every host is "pinged" at once — DNS lookup plus TCP connect, as ICMP
//! needs privileges and many mirrors drop it. Since all pings start
//! together, the first five to connect are the five lowest latencies:
//! each is sent its HEAD right away, with no waiting on slow hosts. The
//! HEAD follows redirects, as a mount does.
//! Every change to a URL's results goes out as Event.mirror_probe_event.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use leafkvm_common::proto;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT_RANGES, CONTENT_LENGTH, USER_AGENT};
use reqwest::{Client, Url};
use tokio::task::JoinSet;

use crate::properties::Bus;
use crate::utils::download::HTTP_USER_AGENT;

const MAX_URLS: usize = 16;
const HEAD_COUNT: usize = 5;
const PING_TIMEOUT: Duration = Duration::from_secs(3);
const HEAD_TIMEOUT: Duration = Duration::from_secs(8);

static NEXT_PROBE_ID: AtomicU32 = AtomicU32::new(1);

/// One URL as the client sent it (events echo it verbatim) and parsed.
struct Target {
    text: String,
    url: Url,
}

pub fn start_probe(bus: &Bus, request: proto::ProbeMirrorsRequest) -> Result<u32, String> {
    let mut targets: Vec<Target> = Vec::new();
    for text in request.urls {
        if targets.iter().any(|t| t.text == text) {
            continue;
        }
        let url = Url::parse(&text)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
            .ok_or_else(|| format!("not an http(s) URL: {text:?}"))?;
        targets.push(Target { text, url });
    }
    if targets.is_empty() {
        return Err("no URLs to probe".into());
    }
    if targets.len() > MAX_URLS {
        return Err(format!("at most {MAX_URLS} URLs, got {}", targets.len()));
    }

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(HTTP_USER_AGENT));
    let client = Client::builder()
        .default_headers(headers)
        .timeout(HEAD_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

    let probe_id = NEXT_PROBE_ID.fetch_add(1, Ordering::Relaxed);
    tokio::spawn(run(bus.clone(), client, probe_id, targets));
    Ok(probe_id)
}

async fn run(bus: Bus, client: Client, probe_id: u32, targets: Vec<Target>) {
    let send = |event: proto::MirrorProbeEvent| {
        bus.event(proto::Event {
            event: Some(proto::event::Event::MirrorProbeEvent(event)),
        });
    };
    let mut pings = JoinSet::new();
    for target in targets {
        pings.spawn(async move {
            let result = ping(&target.url).await;
            (target, result)
        });
    }
    let mut heads = JoinSet::new();
    let mut headed = 0;
    loop {
        tokio::select! {
            Some(joined) = pings.join_next() => {
                let Ok((target, result)) = joined else { continue };
                let mut event = proto::MirrorProbeEvent {
                    probe_id,
                    url: target.text.clone(),
                    ..Default::default()
                };
                match result {
                    Ok(ping_ms) => {
                        event.ping_ms = Some(ping_ms);
                        if headed < HEAD_COUNT {
                            headed += 1;
                            let client = client.clone();
                            heads.spawn(async move {
                                let result = head(&client, target.url).await;
                                (target.text, ping_ms, result)
                            });
                        }
                    }
                    Err(e) => event.error = Some(e),
                }
                send(event);
            }
            Some(joined) = heads.join_next() => {
                let Ok((url, ping_ms, result)) = joined else { continue };
                let (head, error) = match result {
                    Ok(head) => (Some(head), None),
                    Err(e) => (None, Some(e)),
                };
                send(proto::MirrorProbeEvent {
                    probe_id,
                    url,
                    ping_ms: Some(ping_ms),
                    head,
                    error,
                    done: false,
                });
            }
            else => break,
        }
    }
    send(proto::MirrorProbeEvent {
        probe_id,
        done: true,
        ..Default::default()
    });
}

/// DNS lookup plus TCP connect to the URL's host, in milliseconds.
async fn ping(url: &Url) -> Result<u32, String> {
    // host_str keeps IPv6 literals bracketed, as "host:port" needs.
    let host = url.host_str().unwrap_or_default();
    let port = url.port_or_known_default().unwrap_or(443);
    let started = Instant::now();
    match tokio::time::timeout(
        PING_TIMEOUT,
        tokio::net::TcpStream::connect(format!("{host}:{port}")),
    )
    .await
    {
        Ok(Ok(_stream)) => Ok(millis(started.elapsed())),
        Ok(Err(e)) => Err(format!("cannot connect: {e}")),
        Err(_) => Err(format!("no connection within {} s", PING_TIMEOUT.as_secs())),
    }
}

async fn head(client: &Client, url: Url) -> Result<proto::MirrorHead, String> {
    let started = Instant::now();
    let response = client.head(url.clone()).send().await.map_err(|e| {
        // reqwest's own message is generic; the cause says what failed.
        let mut text = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(cause) = source {
            text = format!("{text}: {cause}");
            source = cause.source();
        }
        text
    })?;
    let headers = response.headers();
    Ok(proto::MirrorHead {
        status: response.status().as_u16().into(),
        size: headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok()),
        accepts_ranges: headers
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("bytes")),
        latency_ms: millis(started.elapsed()),
        redirected_to: (response.url() != &url).then(|| response.url().to_string()),
    })
}

fn millis(elapsed: Duration) -> u32 {
    elapsed.as_millis().try_into().unwrap_or(u32::MAX)
}
