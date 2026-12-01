// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! wpa_supplicant control socket client (wpa_ctrl protocol over unix
//! datagram sockets): request/response commands, and an attached event
//! stream with a PING keepalive so a dead daemon ends the stream instead
//! of hanging it.

use std::{
    future::Future as _,
    pin::Pin,
    time::{self, Duration},
};

use color_eyre::eyre::{self, bail, WrapErr as _};
use futures_util::Stream;
use leafkvm_common::proto::ErrorCode;
use tokio::{io::ReadBuf, net::UnixDatagram};

use super::generate::{wlan_ifname, WPA_SUPPLICANT_CTRL_DIR};
use super::wpa_parse::{
    parse_bss_info, parse_network_list, parse_response, parse_wifi_scan_data, BssInfo,
    NetworkEntry, SignalPollResponse, StatusResponse, WifiScanEntry,
};
use crate::error::Coded;

/// A daemon stopped between our send and its reply never answers, and the
/// wlan actor serves nothing else while it waits (quick mode switches).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Event lines and per-interface responses the request path must skip.
fn is_unsolicited(data: &[u8]) -> bool {
    data.starts_with(b"<") || data.starts_with(b"IFNAME=")
}

pub struct WpaCtrlSocket {
    /// Our end is a named socket wpa_supplicant replies to; the tempfile
    /// unlinks it on drop.
    dgram: tempfile::NamedTempFile<UnixDatagram>,
}

impl WpaCtrlSocket {
    /// Connect to the configured wlan interface's control socket; fails if
    /// wpa_supplicant is not running.
    pub fn connect_default() -> tokio::io::Result<Self> {
        Self::connect(&format!("{WPA_SUPPLICANT_CTRL_DIR}/{}", wlan_ifname()))
    }

    pub fn connect(socket: &str) -> tokio::io::Result<Self> {
        let dgram = tempfile::Builder::new()
            .prefix("wpa-ctrl")
            .make(|path| UnixDatagram::bind(path))?;
        dgram.as_file().connect(socket)?;
        Ok(Self { dgram })
    }

    async fn request(&mut self, cmd: &[u8]) -> eyre::Result<Vec<u8>> {
        let socket = self.dgram.as_file_mut();
        socket.send(cmd).await?;

        let mut buffer = vec![0u8; 16384];
        let deadline = time::Instant::now() + REQUEST_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(time::Instant::now());
            if remaining == Duration::ZERO {
                bail!("timeout waiting for wpa_supplicant response");
            }
            match tokio::time::timeout(remaining, socket.recv(&mut buffer)).await {
                Ok(Ok(len)) => {
                    let data = &buffer[..len];
                    if is_unsolicited(data) {
                        tracing::debug!(
                            "skipping unsolicited message on request socket: {}",
                            String::from_utf8_lossy(data)
                        );
                        continue;
                    }
                    return Ok(data.to_vec());
                }
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => {
                    bail!("timeout waiting for wpa_supplicant response");
                }
            }
        }
    }

    async fn command(&mut self, cmd: &str) -> eyre::Result<()> {
        let response = self.request(cmd.as_bytes()).await?;
        if response.starts_with(b"FAIL-BUSY") {
            return Err(Coded::new(
                ErrorCode::Busy,
                format!("wpa_supplicant is busy, cannot {cmd:?} now"),
            )
            .into());
        }
        if !response.starts_with(b"OK") {
            bail!(
                "wpa_supplicant rejected {cmd:?}: {}",
                String::from_utf8_lossy(&response)
            );
        }
        Ok(())
    }

    pub async fn status(&mut self) -> eyre::Result<StatusResponse> {
        let response = self.request(b"STATUS").await?;
        if response.starts_with(b"FAIL") {
            bail!("STATUS failed: {}", String::from_utf8_lossy(&response));
        }
        parse_response(&response).wrap_err("failed to parse STATUS response")
    }

    pub async fn signal_poll(&mut self) -> eyre::Result<SignalPollResponse> {
        let response = self.request(b"SIGNAL_POLL").await?;
        if response.starts_with(b"FAIL") {
            bail!("SIGNAL_POLL failed: {}", String::from_utf8_lossy(&response));
        }
        parse_response(&response).wrap_err("failed to parse SIGNAL_POLL response")
    }

    pub async fn scan_results(&mut self) -> eyre::Result<Vec<WifiScanEntry>> {
        let response = self.request(b"SCAN_RESULTS").await?;
        Ok(parse_wifi_scan_data(&String::from_utf8_lossy(&response)))
    }

    pub async fn list_networks(&mut self) -> eyre::Result<Vec<NetworkEntry>> {
        let response = self.request(b"LIST_NETWORKS").await?;
        Ok(parse_network_list(&String::from_utf8_lossy(&response)))
    }

    /// Re-read the config file, replacing the in-memory network list.
    pub async fn reconfigure(&mut self) -> eyre::Result<()> {
        self.command("RECONFIGURE").await
    }

    pub async fn remove_network(&mut self, id: Option<i32>) -> eyre::Result<()> {
        match id {
            Some(id) => self.command(&format!("REMOVE_NETWORK {id}")).await,
            None => self.command("REMOVE_NETWORK all").await,
        }
    }

    pub async fn set_network(&mut self, id: i32, key: &str, value: &str) -> eyre::Result<()> {
        self.command(&format!("SET_NETWORK {id} {key} {value}"))
            .await
    }

    pub async fn reassociate(&mut self) -> eyre::Result<()> {
        self.command("REASSOCIATE").await
    }

    pub async fn start_scan(&mut self) -> eyre::Result<()> {
        self.command("SCAN").await
    }

    pub async fn disconnect(&mut self) -> eyre::Result<()> {
        self.command("DISCONNECT").await
    }

    pub async fn bss_info(&mut self, bssid: &str) -> eyre::Result<BssInfo> {
        let response = self.request(format!("BSS {bssid}").as_bytes()).await?;
        if response.starts_with(b"FAIL") || response.is_empty() {
            bail!("BSS {bssid} failed: {}", String::from_utf8_lossy(&response));
        }
        parse_bss_info(&response).wrap_err_with(|| format!("failed to parse BSS info for {bssid}"))
    }

    /// ATTACH and become an event stream. The daemon then mirrors every
    /// unsolicited event line to this socket.
    pub async fn into_event_socket(mut self) -> eyre::Result<WpaEventSocket> {
        let response = self.request(b"ATTACH").await?;
        if !response.starts_with(b"OK") {
            bail!(
                "failed to attach to wpa_supplicant events: {}",
                String::from_utf8_lossy(&response)
            );
        }
        Ok(WpaEventSocket::new(self.dgram))
    }

    /// Majority vote over the Country IE of the strongest visible APs.
    /// None = not enough agreeing beacons for a confident answer.
    pub async fn auto_detect_country_code(&mut self) -> eyre::Result<Option<String>> {
        // Query enough strongest APs to avoid flip-flopping in mixed-country neighbourhoods.
        const MAX_APS_TO_QUERY: usize = 20;
        const MIN_APS_FOR_DETECTION: usize = 3;
        const MIN_CONSENSUS_RATIO: f64 = 0.6;

        let mut scan_results = self.scan_results().await?;
        scan_results.sort_by_key(|ap| -ap.signal_level);

        let aps_to_query: Vec<_> = scan_results
            .iter()
            .filter(|ap| !ap.bssid.is_empty())
            .take(MAX_APS_TO_QUERY)
            .collect();

        if aps_to_query.len() < MIN_APS_FOR_DETECTION {
            tracing::debug!("too few APs ({}) for country detection", aps_to_query.len());
            return Ok(None);
        }

        let mut votes: std::collections::HashMap<String, usize> = Default::default();
        let mut answered = 0usize;
        for ap in &aps_to_query {
            match self.bss_info(&ap.bssid).await {
                Ok(bss) => {
                    let Some(code) = bss.country_code() else {
                        continue;
                    };
                    if code.len() == 2 && code.chars().all(|c| c.is_ascii_uppercase()) {
                        *votes.entry(code).or_insert(0) += 1;
                        answered += 1;
                    } else {
                        tracing::debug!(
                            "ignoring malformed country code {code:?} from {}",
                            ap.bssid
                        );
                    }
                }
                Err(e) => tracing::warn!("BSS query for {} failed: {e:#}", ap.bssid),
            }
        }

        if answered < MIN_APS_FOR_DETECTION {
            tracing::debug!("too few country-bearing beacons ({answered}) for detection");
            return Ok(None);
        }

        let (best, count) = votes.iter().max_by_key(|(_, count)| **count).unwrap();
        let ratio = *count as f64 / answered as f64;
        if ratio >= MIN_CONSENSUS_RATIO {
            tracing::debug!("detected country {best} with {count}/{answered} votes");
            Ok(Some(best.clone()))
        } else {
            tracing::debug!("no country consensus: best {best} at {:.0}%", ratio * 100.0);
            Ok(None)
        }
    }
}

/// How long the event socket stays silent before probing the daemon, and
/// how long the daemon gets to answer the probe.
const TIMEOUT: Duration = Duration::from_millis(1000);
const PING_TIMEOUT: Duration = Duration::from_millis(100);

pub struct WpaEventSocket {
    dgram: tempfile::NamedTempFile<UnixDatagram>,
    timeout: Pin<Box<tokio::time::Sleep>>,
    ping_sent: bool,
    terminated: bool,
    buffer: Box<[u8]>,
}

impl WpaEventSocket {
    fn new(dgram: tempfile::NamedTempFile<UnixDatagram>) -> Self {
        Self {
            dgram,
            timeout: Box::pin(tokio::time::sleep(TIMEOUT)),
            ping_sent: false,
            terminated: false,
            buffer: vec![0u8; 1000].into_boxed_slice(),
        }
    }
}

impl Stream for WpaEventSocket {
    type Item = Vec<u8>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll::*;

        if self.terminated {
            return Ready(None);
        }

        if self.timeout.as_mut().poll(cx).is_ready() {
            if !self.ping_sent {
                if let Err(e) = self.dgram.as_file().try_send(b"PING") {
                    tracing::warn!("failed to ping wpa_supplicant: {e}");
                    return Ready(None);
                }
                self.ping_sent = true;
                self.timeout
                    .as_mut()
                    .reset(tokio::time::Instant::now() + PING_TIMEOUT);
            } else {
                tracing::warn!("wpa_supplicant event socket ping timeout");
                return Ready(None);
            }
        }

        let this = &mut *self;
        let mut poll_buf = ReadBuf::new(&mut this.buffer);
        loop {
            match this.dgram.as_file().poll_recv(cx, &mut poll_buf) {
                Ready(Ok(())) => {
                    let data = poll_buf.filled().to_vec();
                    this.timeout
                        .as_mut()
                        .reset(tokio::time::Instant::now() + TIMEOUT);
                    if data == b"PONG\n" {
                        this.ping_sent = false;
                        poll_buf.clear();
                        continue;
                    }
                    if data.starts_with(b"<3>CTRL-EVENT-TERMINATING") {
                        this.terminated = true;
                    }
                    break Ready(Some(data));
                }
                Ready(Err(e)) => {
                    tracing::warn!("wpa_supplicant event socket error: {e}");
                    break Ready(None);
                }
                Pending => break Pending,
            }
        }
    }
}

impl Drop for WpaEventSocket {
    fn drop(&mut self) {
        let _ = self.dgram.as_file().try_send(b"DETACH");
    }
}
