// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Manual test: export a remote ISO as a local NBD block device, with
//! reads served by HTTP range requests (the successor of the old
//! `bin/test.rs` Ubuntu mount test).
//!
//! Needs root and the nbd kernel module:
//!
//! ```text
//! modprobe nbd
//! cargo run -p tiny-nbd --example http_mount [-- <url> [<device>]]
//! ```
//!
//! Defaults to an Ubuntu desktop image from the TUNA mirror on
//! /dev/nbd0. While it runs, the device can be read like any block
//! device (`dd if=/dev/nbd0 bs=1M count=1 | file -`, or mount it
//! read-only); Ctrl-C disconnects and cleans up.

use reqwest::header::{HeaderMap, HeaderValue, CONTENT_LENGTH, RANGE, USER_AGENT};
use reqwest::{Client, StatusCode, Url};
use tiny_nbd::{BlockBackend, NbdOptions, NbdSession};

const DEFAULT_URL: &str =
    "https://mirrors.tuna.tsinghua.edu.cn/ubuntu-releases/25.04/ubuntu-25.04-desktop-amd64.iso";
const DEFAULT_DEVICE: &str = "/dev/nbd0";
/// Some mirrors answer range requests differently for unknown agents.
const HTTP_USER_AGENT: &str = "curl/8.7.1";

struct HttpBackend {
    client: Client,
    url: Url,
    size: u64,
}

impl BlockBackend for HttpBackend {
    fn size(&self) -> u64 {
        self.size
    }

    async fn read(&mut self, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
        let end = offset + len as u64 - 1;
        let response = self
            .client
            .get(self.url.clone())
            .header(RANGE, format!("bytes={offset}-{end}"))
            .send()
            .await
            .map_err(io_other)?;
        if !(response.status() == StatusCode::PARTIAL_CONTENT
            || response.status() == StatusCode::OK)
        {
            return Err(std::io::Error::other(format!(
                "HTTP range request failed with status {}",
                response.status()
            )));
        }
        let body = response.bytes().await.map_err(io_other)?;
        Ok(body.to_vec())
    }
}

fn io_other<E: std::fmt::Display>(e: E) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let mut args = std::env::args().skip(1);
    let url: Url = args.next().as_deref().unwrap_or(DEFAULT_URL).parse()?;
    let device = args.next().unwrap_or_else(|| DEFAULT_DEVICE.to_string());

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(HTTP_USER_AGENT));
    let client = Client::builder().default_headers(headers).build()?;

    let head = client.head(url.clone()).send().await?;
    if !head.status().is_success() {
        return Err(format!("HEAD request failed with status {}", head.status()).into());
    }
    let size: u64 = head
        .headers()
        .get(CONTENT_LENGTH)
        .ok_or("remote image is missing the content-length header")?
        .to_str()?
        .parse()?;
    println!("remote image {url} is {size} bytes");

    let backend = HttpBackend { client, url, size };
    let session = NbdSession::start(&device, backend, NbdOptions::default()).await?;
    session.wait_ready().await?;
    println!("{device} is ready; try `dd if={device} bs=1M count=1 | file -`");
    println!("press Ctrl-C to disconnect");

    tokio::signal::ctrl_c().await?;
    println!("disconnecting");
    session.shutdown().await?;
    Ok(())
}
