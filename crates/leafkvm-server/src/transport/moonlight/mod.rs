// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Native Rust Moonlight / Sunshine Host transport for `leafkvm-server`.
//!
//! Exposes standard Moonlight ports (HTTP 47989, HTTPS mTLS 47984, RTSP 48010,
//! Video UDP 47998, Control ENet 47999, Audio UDP 48000) and plugs directly into
//! the shared hardware video encoder (`media::video::open_stream`), audio capture,
//! and USB Gadget HID (`input::Source`) pipelines.

mod audio;
mod clients;
mod control;
mod crypto;
mod fec;
mod http;
mod rtsp;
mod video;

use std::sync::Arc;

use color_eyre::eyre;
use tokio::sync::{broadcast, watch, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::config;

#[derive(Clone, Debug)]
pub struct MoonlightConfig {
    pub http_port: u16,
    pub https_port: u16,
    pub rtsp_port: u16,
    pub video_port: u16,
    pub control_port: u16,
    pub audio_port: u16,
    pub fec_percentage: u8,
    pub encrypt_video: bool,
}

impl Default for MoonlightConfig {
    fn default() -> Self {
        Self {
            http_port: 47989,
            https_port: 47984,
            rtsp_port: 48010,
            video_port: 47998,
            control_port: 47999,
            audio_port: 48000,
            fec_percentage: 20,
            encrypt_video: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SessionKeys {
    pub remote_input_key: Vec<u8>,
    pub remote_input_key_id: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoFormat {
    H264,
    Hevc,
}

#[derive(Clone, Debug)]
pub(crate) struct VideoStreamContext {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub packet_size: usize,
    pub bitrate_bps: usize,
    pub minimum_fec_packets: u32,
    pub video_format: VideoFormat,
    pub encrypt_video: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct AudioStreamContext {
    pub packet_duration_ms: u32,
    pub encrypt_audio: bool,
}

struct ActiveSession {
    app_id: i32,
    keys_tx: watch::Sender<SessionKeys>,
    video_ctx: Option<VideoStreamContext>,
    #[allow(dead_code)]
    audio_ctx: Option<AudioStreamContext>,
    idr_tx: broadcast::Sender<()>,
    stream_stop: Option<CancellationToken>,
    video_task: Option<JoinHandle<()>>,
    control_task: Option<JoinHandle<()>>,
    audio_task: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub(crate) struct SessionManager {
    config: MoonlightConfig,
    inner: Arc<Mutex<Option<ActiveSession>>>,
    shutdown: CancellationToken,
}

impl SessionManager {
    fn new(config: MoonlightConfig, shutdown: CancellationToken) -> Self {
        Self {
            config,
            inner: Arc::new(Mutex::new(None)),
            shutdown,
        }
    }

    pub(crate) async fn has_active_session(&self) -> bool {
        self.inner.lock().await.is_some()
    }

    pub(crate) async fn current_app_id(&self) -> i32 {
        self.inner.lock().await.as_ref().map_or(0, |s| s.app_id)
    }

    pub(crate) async fn launch(&self, app_id: i32, keys: SessionKeys) {
        self.stop().await;
        let (keys_tx, _) = watch::channel(keys);
        let (idr_tx, _) = broadcast::channel(4);
        let mut guard = self.inner.lock().await;
        *guard = Some(ActiveSession {
            app_id,
            keys_tx,
            video_ctx: None,
            audio_ctx: None,
            idr_tx,
            stream_stop: None,
            video_task: None,
            control_task: None,
            audio_task: None,
        });
        info!("moonlight: session launched (app_id={app_id})");
    }

    pub(crate) async fn resume(&self, keys: SessionKeys) {
        let mut guard = self.inner.lock().await;
        if let Some(session) = guard.as_mut() {
            session.keys_tx.send_replace(keys);
            let _ = session.idr_tx.send(());
            info!("moonlight: session resumed (app_id={})", session.app_id);
        } else {
            let (keys_tx, _) = watch::channel(keys);
            let (idr_tx, _) = broadcast::channel(4);
            *guard = Some(ActiveSession {
                app_id: 1,
                keys_tx,
                video_ctx: None,
                audio_ctx: None,
                idr_tx,
                stream_stop: None,
                video_task: None,
                control_task: None,
                audio_task: None,
            });
            info!("moonlight: session initialized via resume");
        }
    }

    pub(crate) async fn set_stream_contexts(
        &self,
        video_ctx: VideoStreamContext,
        audio_ctx: AudioStreamContext,
    ) {
        let mut guard = self.inner.lock().await;
        if let Some(session) = guard.as_mut() {
            session.video_ctx = Some(video_ctx);
            session.audio_ctx = Some(audio_ctx);
        }
    }

    pub(crate) async fn start_streaming(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        let session = guard
            .as_mut()
            .ok_or_else(|| "no active session".to_string())?;
        let video_ctx = session
            .video_ctx
            .clone()
            .ok_or_else(|| "missing video stream context from ANNOUNCE".to_string())?;

        // Stop any previous streaming tasks from an earlier connection.
        if let Some(prev_stop) = session.stream_stop.take() {
            prev_stop.cancel();
        }
        if let Some(prev_task) = session.video_task.take() {
            let _ = prev_task.await;
        }
        if let Some(prev_ctrl) = session.control_task.take() {
            let _ = prev_ctrl.await;
        }
        if let Some(prev_audio) = session.audio_task.take() {
            let _ = prev_audio.await;
        }

        let stream_stop = self.shutdown.child_token();
        let video_port = self.config.video_port;
        let control_port = self.config.control_port;
        let fec_pct = self.config.fec_percentage;
        let keys_rx_v = session.keys_tx.subscribe();
        let keys_rx_c = session.keys_tx.subscribe();
        let idr_tx_c = session.idr_tx.clone();
        let idr_rx_v = session.idr_tx.subscribe();
        let stop_v = stream_stop.clone();
        let stop_c = stream_stop.clone();

        session.stream_stop = Some(stream_stop);
        session.video_task = Some(tokio::spawn(async move {
            video::run_video_stream(video_port, fec_pct, video_ctx, keys_rx_v, idr_rx_v, stop_v)
                .await;
        }));
        session.control_task = Some(tokio::spawn(async move {
            control::run_control_stream(control_port, keys_rx_c, idr_tx_c, stop_c).await;
        }));
        if let Some(audio_ctx) = session.audio_ctx.clone() {
            let audio_port = self.config.audio_port;
            let keys_rx_a = session.keys_tx.subscribe();
            let stop_a = session.stream_stop.as_ref().unwrap().clone();
            session.audio_task = Some(tokio::spawn(async move {
                audio::run_audio_stream(audio_port, audio_ctx, keys_rx_a, stop_a).await;
            }));
        }
        Ok(())
    }

    pub(crate) async fn stop(&self) {
        let prev = self.inner.lock().await.take();
        if let Some(mut session) = prev {
            if let Some(stop) = session.stream_stop.take() {
                stop.cancel();
            }
            if let Some(task) = session.video_task.take() {
                let _ = task.await;
            }
            if let Some(task) = session.control_task.take() {
                let _ = task.await;
            }
            if let Some(task) = session.audio_task.take() {
                let _ = task.await;
            }
            info!("moonlight: session stopped");
        }
    }
}

/// Supervised top-level task for the Moonlight Host transport.
pub async fn run(ml_config: MoonlightConfig, shutdown: CancellationToken) -> eyre::Result<()> {
    let dir = config::moonlight_dir();
    let (cert_pem, key_pem) =
        tokio::task::spawn_blocking(move || crypto::ensure_host_cert(&dir)).await??;

    let hostname = config::read()
        .network
        .as_ref()
        .and_then(|n| n.hostname.clone())
        .unwrap_or_else(config::default_hostname);
    let unique_id = crypto::deterministic_uuid(config::device::device_id());
    let clients = clients::ClientManager::new(
        config::moonlight_dir().join("clients.json"),
        cert_pem.clone(),
        key_pem.clone(),
    );
    let sessions = SessionManager::new(ml_config.clone(), shutdown.clone());

    info!(
        "moonlight: host starting (hostname={hostname}, uniqueid={unique_id}, http={}, https={}, rtsp={}, video={})",
        ml_config.http_port, ml_config.https_port, ml_config.rtsp_port, ml_config.video_port
    );

    let http_fut = http::run_http(
        ml_config.clone(),
        hostname.clone(),
        unique_id.clone(),
        clients.clone(),
        sessions.clone(),
        shutdown.clone(),
    );
    let https_fut = http::run_https(
        ml_config.clone(),
        hostname,
        unique_id,
        &cert_pem,
        &key_pem,
        clients,
        sessions.clone(),
        shutdown.clone(),
    );
    let rtsp_fut = rtsp::run(ml_config, sessions.clone(), shutdown.clone());

    let res = tokio::try_join!(http_fut, https_fut, rtsp_fut);
    sessions.stop().await;
    if let Err(e) = res {
        warn!("moonlight: server exited with error: {e:#}");
        return Err(e);
    }
    Ok(())
}
