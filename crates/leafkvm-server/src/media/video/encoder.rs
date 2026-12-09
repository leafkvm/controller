// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The H.264/H.265 stream encoder and the client-requirements framework.
//!
//! There is exactly ONE stream encoder instance at a time (the VEPU511 is
//! effectively a serial resource, and two full-rate channels would halve
//! each other), but any number of stream clients — WebRTC connections,
//! the RustDesk bridge, SD-card recording — may consume its output
//! concurrently. Each client opens a [`StreamHandle`] describing what it
//! needs ([`StreamRequirements`]); the manager resolves the active set into
//! one concrete [`EncoderSettings`] and retunes the encoder:
//!
//!   - no clients      -> encoder off (the consumer detaches from capture)
//!   - one client      -> tuned to fit that client best
//!   - multiple clients -> a common denominator of their requirements
//!
//! The resolution policy lives in [`resolve`]: each client brings its
//! capability (what it can decode); the shared `EncoderConfig`
//! decides how bitrate and intra refresh work. When the clients have no
//! codec in common the encoder stops producing while they stay
//! registered, and resumes when the set changes.
//!
//! The encoder itself is a [`FrameConsumer`]: it attaches to the capture
//! source when the first client appears and submits the capture DMA-BUFs to
//! an in-kernel KMPP channel while they are still being captured
//! (progressive input: the encoder reads no row before the receiver wrote
//! it, so the encode runs behind the capture and ends ~0.3 ms after the
//! frame's last row). A drain task fans the encoded packets out on a
//! broadcast channel that every handle subscribes to.

use std::collections::HashMap;
use std::ops::Deref;
use std::os::fd::AsRawFd as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto;
use rk_kmpp::types::{
    color_primaries, color_space, color_trc, Coding, FrameFormat, HeaderMode, RcMode,
};
use rk_kmpp::venc::{FrameDesc, InputMode, InputStatus, Venc, VencInit};
use rk_kmpp::Kmpp;
use tokio::io::unix::AsyncFd;
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, trace, warn};

use crate::config;
use crate::media::auto_bitrate;
use crate::media::video::chroma444;
use crate::media::video::source::{self, BufferHold, Frame, FrameConsumer, SourceParams, Verdict};
use leafkvm_common::{ColorInfo, ColorRange, ColorSpace};

// ---- Client-facing API -----------------------------------------------------

pub use super::settings::StreamRequirements;
use super::settings::{resolve, EncoderSettings, RefreshTiming};

/// Which stream an [`EncodedPacket`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// The ordinary 4:2:0 stream (Chroma444 off).
    Single,
    /// One double-width carrier: picture/averages left, Haar detail right.
    Chroma444,
}

/// One encoded stream packet as fanned out to every client.
#[derive(Debug)]
pub struct EncodedPacket {
    pub codec: proto::VideoCodec,
    pub view: View,
    /// IDR. WebSocket clients gate stream (re)entry on it; WebRTC doesn't
    /// need it (str0m depacketizes headers itself).
    pub keyframe: bool,
    /// Capture start of the source frame, CLOCK_MONOTONIC microseconds
    /// (drives RTP timestamps downstream).
    pub ts_us: i64,
    /// Source frame sequence number of the capture session.
    pub seq: u64,
    /// Source frame rate (numerator, denominator).
    pub fps: (u64, u64),
    pub data: Vec<u8>,
}

/// A registered stream client. Dropping it unregisters the client; when the
/// last handle goes, the encoder shuts down.
pub struct StreamHandle {
    id: u64,
    packets: broadcast::Receiver<Arc<EncodedPacket>>,
    /// This client holds the encoder input back ([`Self::set_backlogged`]).
    backlogged: bool,
}

impl StreamHandle {
    /// Receive the next encoded packet. A lagging client gets
    /// `RecvError::Lagged` and should resync on the next keyframe (after
    /// calling [`Self::request_keyframe`]).
    pub async fn recv(&mut self) -> Result<Arc<EncodedPacket>, broadcast::error::RecvError> {
        self.packets.recv().await
    }

    /// Ask for an IDR on the next frame (PLI, stream (re)start, lag resync).
    pub fn request_keyframe(&self) {
        SHARED.keyframe.store(true, Ordering::Relaxed);
    }

    /// Replace this client's decode requirements in place and re-resolve the
    /// shared encoder settings (e.g. when a downstream bridge's peer set changes).
    pub fn update_requirements(&self, requirements: StreamRequirements) {
        let mut table = SHARED.clients.lock().unwrap();
        if let Some(slot) = table.clients.get_mut(&self.id) {
            if *slot != requirements {
                *slot = requirements;
                resolve_and_publish(&table);
            }
        }
    }

    /// While set, the encoder skips its input frames: this client's queue
    /// still holds earlier frames (the WebSocket transport's input
    /// backpressure). Skipping before the encoder keeps every client's
    /// reference chain intact, and a frame the link cannot carry yet is
    /// never encoded. The fewer input frames also lower the wall-clock
    /// bitrate: the kernel RC budgets per *frame* from the configured fps
    /// (`bit_per_frame = bps / fps_out`, rc_model.c).
    pub fn set_backlogged(&mut self, on: bool) {
        if on != self.backlogged {
            self.backlogged = on;
            if on {
                SHARED.backlogged.fetch_add(1, Ordering::Relaxed);
            } else {
                SHARED.backlogged.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.set_backlogged(false);
        let mut table = SHARED.clients.lock().unwrap();
        table.clients.remove(&self.id);
        resolve_and_publish(&table);
        // encoder_attached stays set: the consumer notices the empty table
        // on its next frame, detaches, and clears it (under this mutex).
    }
}

/// Register a stream client, starting the encoder if it is the first one.
pub fn open_stream(requirements: StreamRequirements) -> eyre::Result<StreamHandle> {
    let mut table = SHARED.clients.lock().unwrap();
    let id = table.next_id;
    table.next_id += 1;
    info!(
        "video stream client {:?} (#{id}) opened: {requirements:?}",
        requirements.label
    );
    table.clients.insert(id, requirements);
    resolve_and_publish(&table);

    let need_attach = !table.encoder_attached;
    table.encoder_attached = true;
    drop(table);

    if need_attach {
        if let Err(e) = source::attach(Box::new(EncoderConsumer::new())) {
            let mut table = SHARED.clients.lock().unwrap();
            table.clients.remove(&id);
            table.encoder_attached = false;
            resolve_and_publish(&table);
            return Err(e);
        }
    }

    Ok(StreamHandle {
        id,
        packets: SHARED.packets.subscribe(),
        backlogged: false,
    })
}

// ---- Manager state ---------------------------------------------------------

struct ClientTable {
    next_id: u64,
    clients: HashMap<u64, StreamRequirements>,
    /// An [`EncoderConsumer`] is attached to the capture source. Set/cleared
    /// only while holding the `clients` mutex, so open-vs-detach races
    /// serialize.
    encoder_attached: bool,
}

struct Shared {
    clients: Mutex<ClientTable>,
    /// The resolved settings the encoder should be running.
    settings: watch::Sender<EncoderSettings>,
    packets: broadcast::Sender<Arc<EncodedPacket>>,
    /// One-shot IDR request from any client.
    keyframe: AtomicBool,
    /// Clients currently backlogged ([`StreamHandle::set_backlogged`]).
    backlogged: AtomicU32,
    /// Cumulative encoded bytes for the output bucket.
    out_bytes: AtomicU64,
    run_state: watch::Sender<RunState>,
    /// Registered clients, for `stream_info` (not part of the settings,
    /// which would turn every join into an encoder rebuild check).
    viewers: watch::Sender<u32>,
}

/// What the encoder is actually running. [`current_settings`] resolves
/// without a channel (no signal, no clients), so it says nothing about a
/// stream while this is `Off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Off,
    /// One KMPP channel: there are clients, a capture session and a common
    /// codec.
    Plain,
    /// The same, as a double-width Chroma444 carrier (settings + an eligible
    /// source).
    Chroma444,
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    clients: Mutex::new(ClientTable {
        next_id: 1,
        clients: HashMap::new(),
        encoder_attached: false,
    }),
    settings: watch::channel(EncoderSettings::fallback()).0,
    packets: broadcast::channel(256).0,
    keyframe: AtomicBool::new(false),
    backlogged: AtomicU32::new(0),
    out_bytes: AtomicU64::new(0),
    run_state: watch::channel(RunState::Off).0,
    viewers: watch::channel(0).0,
});

/// Recompute the resolved settings from the current client set and the
/// persisted EncoderConfig, and publish if they changed. The running
/// encoder picks the change up on its next frame.
fn resolve_and_publish(table: &ClientTable) {
    let config = config::read().encoder.clone().unwrap_or_default();
    let clients: Vec<&StreamRequirements> = table.clients.values().collect();
    let resolved = resolve(
        &clients,
        &config,
        crate::media::auto_bitrate::capped_tier_kbps,
        auto_bitrate::estimate_driven(),
    );
    SHARED.viewers.send_if_modified(|current| {
        let changed = *current != clients.len() as u32;
        *current = clients.len() as u32;
        changed
    });
    SHARED.settings.send_if_modified(|current| {
        if *current == resolved {
            return false;
        }
        info!(
            "encoder settings resolved: {resolved:?} ({} clients)",
            clients.len()
        );
        *current = resolved;
        true
    });
}

// ---- Requirements resolution -----------------------------------------------

/// Re-run requirements resolution outside of a client or config change.
/// Used by the auto-bitrate controller when its tier moves: nothing the
/// resolver watches changed, only the tier it reads. The running encoder
/// applies a bitrate-only change in place.
pub fn retune() {
    resolve_and_publish(&SHARED.clients.lock().unwrap());
}

/// The settings the encoder is currently resolved to (last published
/// value; the fallback seed before the first client appears).
pub fn current_settings() -> EncoderSettings {
    *SHARED.settings.borrow()
}

/// Watch the resolved settings (drives the `stream_info` property).
pub fn subscribe_settings() -> watch::Receiver<EncoderSettings> {
    SHARED.settings.subscribe()
}

pub fn viewers() -> u32 {
    *SHARED.viewers.borrow()
}

/// Watch [`viewers`] (drives the `stream_info` property).
pub fn subscribe_viewers() -> watch::Receiver<u32> {
    SHARED.viewers.subscribe()
}

pub fn run_state() -> RunState {
    *SHARED.run_state.borrow()
}

/// Watch [`run_state`] (drives the `stream_info` property).
pub fn subscribe_run_state() -> watch::Receiver<RunState> {
    SHARED.run_state.subscribe()
}

pub(super) fn request_packed_keyframe() {
    SHARED.keyframe.store(true, Ordering::Relaxed);
}

fn set_run_state(state: RunState) {
    SHARED.run_state.send_if_modified(|current| {
        let changed = *current != state;
        *current = state;
        changed
    });
}

/// One KMPP channel, plus the capture buffers its tracked frames hold until
/// the frame's record comes back (by `dts`). Field order matters: the
/// channel closes (the encoder lets go of every buffer) before the holds
/// hand the buffers back to the capture.
pub(super) struct Channel {
    venc: AsyncFd<Venc>,
    inflight: Mutex<HashMap<i64, Inflight>>,
}

struct Inflight {
    _hold: BufferHold,
    /// Capture end (CLOCK_MONOTONIC us), once known: latency statistics.
    end_us: Option<i64>,
}

impl Channel {
    fn new(venc: Venc) -> std::io::Result<Arc<Channel>> {
        Ok(Arc::new(Channel {
            venc: AsyncFd::new(venc)?,
            inflight: Mutex::new(HashMap::new()),
        }))
    }
}

impl Deref for Channel {
    type Target = AsyncFd<Venc>;
    fn deref(&self) -> &AsyncFd<Venc> {
        &self.venc
    }
}

struct EncoderConsumer {
    settings_rx: watch::Receiver<EncoderSettings>,
    config_rx: watch::Receiver<proto::DeviceConfig>,
    current: EncoderSettings,
    venc: Option<Arc<Channel>>,
    drain: Option<tokio::task::JoinHandle<()>>,
    chroma: Option<chroma444::Engine>,
    /// Holds the output to a link-bound target (input frame skipping).
    bucket: auto_bitrate::OutputBucket,
    /// Frames decided at their first progress callback, until they end.
    decided: HashMap<u32, Decision>,
}

/// What became of a frame at its first progress callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// Submitted progressively, `dts` = seq.
    Submitted,
    Skipped,
    /// Admitted, but the encoder queue was full: submitted with a later
    /// record (the hardware is briefly busy, e.g. with a screenshot).
    Retry,
}

enum Admit {
    Detach,
    Skip,
    Submit { idr: bool },
}

impl EncoderConsumer {
    fn new() -> Self {
        EncoderConsumer {
            settings_rx: SHARED.settings.subscribe(),
            config_rx: config::subscribe(),
            current: EncoderSettings::fallback(),
            venc: None,
            drain: None,
            chroma: None,
            bucket: auto_bitrate::OutputBucket::default(),
            decided: HashMap::new(),
        }
    }

    fn teardown(&mut self) {
        // Stop packing/abort unfinished input before the channel goes away.
        drop(self.chroma.take());
        if let Some(drain) = self.drain.take() {
            drain.abort();
        }
        self.venc = None;
        // Frames submitted to the old channel end with it: no complete or
        // abort for them on the new one.
        self.decided
            .values_mut()
            .for_each(|v| *v = Decision::Skipped);
        set_run_state(RunState::Off);
    }

    /// (Re)create the KMPP channel for `settings` at this session's
    /// geometry and respawn the packet drain. Without a codec this only
    /// tears down: frames are dropped until settings bring one back.
    fn build(&mut self, params: &SourceParams, settings: EncoderSettings) -> eyre::Result<()> {
        self.teardown();
        trace!("abr-trace encoder build at {} kbps", settings.bitrate_kbps);

        let Some(codec) = settings.codec else {
            info!("no codec common to every stream client; encoder stopped");
            self.current = settings;
            return Ok(());
        };
        let coding = coding_of(codec);
        let kmpp = Kmpp::open()?;
        if settings.chroma444 {
            if chroma444::eligible(params) {
                return self.build_chroma444(&kmpp, codec, params, settings);
            }
            info!(
                "Chroma444 requested but the source does not qualify ({}x{} {:?} at {}/{} fps); encoding 4:2:0",
                params.width, params.height, params.format, params.fps.0, params.fps.1
            );
        }
        let venc = Venc::create(
            &kmpp,
            &venc_init(coding, params.width, params.encoder_height()),
        )?;
        let geom = EncoderGeometry {
            width: params.width,
            height: params.encoder_height(),
            hor_stride: params.stride,
            ver_stride: params.height,
        };
        let fmt: FrameFormat = params
            .format
            .try_into()
            .map_err(|e| eyre::eyre!("capture format not encodable: {e:?}"))?;
        encoder_cfg_setup(
            &venc,
            geom,
            fmt,
            coding,
            params.color,
            &settings,
            params.fps,
        )?;

        eyre::ensure!(
            venc.supports_progressive(),
            "kmpp without progressive input"
        );
        let venc = Channel::new(venc)?;
        self.drain = Some(tokio::spawn(drain_packets(
            venc.clone(),
            codec,
            params.fps,
            View::Single,
            None,
            params.encoder_height(),
        )));
        self.venc = Some(venc);
        self.current = settings;
        set_run_state(RunState::Plain);
        Ok(())
    }

    /// One double-width channel, progressively fed by the Haar packer.
    fn build_chroma444(
        &mut self,
        kmpp: &Kmpp,
        codec: proto::VideoCodec,
        params: &SourceParams,
        settings: EncoderSettings,
    ) -> eyre::Result<()> {
        let coding = coding_of(codec);
        let width = params.width * 2;
        let geom = EncoderGeometry {
            width,
            height: params.height,
            hor_stride: width,
            ver_stride: params.height,
        };
        let venc = Venc::create(kmpp, &venc_init(coding, width, params.height))?;
        encoder_cfg_setup(
            &venc,
            geom,
            chroma444::OUTPUT_FORMAT,
            coding,
            chroma444::output_color(params),
            &settings,
            params.fps,
        )?;
        chroma444::configure_roi(&venc, params.width, params.height)
            .wrap_err("Chroma444 picture ROI (-3 QP)")?;
        eyre::ensure!(
            venc.supports_progressive(),
            "kmpp without progressive input"
        );
        let venc = Channel::new(venc)?;
        let busy: Arc<chroma444::SetBusy> = Arc::new(Default::default());
        let engine = chroma444::Engine::new(params, venc.clone(), busy.clone())?;
        self.drain = Some(tokio::spawn(drain_packets(
            venc.clone(),
            codec,
            params.fps,
            View::Chroma444,
            Some(busy),
            params.height,
        )));
        self.venc = Some(venc);
        self.chroma = Some(engine);
        self.current = settings;
        set_run_state(RunState::Chroma444);
        info!(
            "Chroma444 on: {width}x{} carrier at {} kbps, picture ROI -3 QP",
            params.height, settings.bitrate_kbps
        );
        Ok(())
    }
}

impl FrameConsumer for EncoderConsumer {
    fn label(&self) -> &'static str {
        "encoder"
    }

    fn start(&mut self, params: &SourceParams) -> eyre::Result<()> {
        {
            let mut table = SHARED.clients.lock().unwrap();
            if table.clients.is_empty() {
                // All clients left while capture was down; nothing to do.
                // Err(_) detaches us, so a later open_stream spawns a fresh
                // consumer.
                table.encoder_attached = false;
                return Err(eyre::eyre!("no stream clients left"));
            }
        }
        self.decided.clear();
        let settings = *self.settings_rx.borrow_and_update();
        let _ = self.config_rx.borrow_and_update();
        self.build(params, settings)
    }

    fn progress(&mut self, params: &SourceParams, frame: &Frame<'_>) -> Verdict {
        let input = InputMode::Progressive {
            ready_rows: frame.rows,
        };
        let idr = match self.decided.get(&frame.seq) {
            Some(Decision::Submitted) => {
                if let Some(engine) = &mut self.chroma {
                    engine.submit(frame, false, false);
                    return Verdict::Continue;
                }
                if let Some(venc) = &self.venc {
                    if let Err(e) = venc.get_ref().progress(frame.seq.into(), frame.rows) {
                        warn!("encoder progress seq={}: {e}", frame.seq);
                    }
                }
                return Verdict::Continue;
            }
            Some(Decision::Skipped) => return Verdict::Continue,
            // The keyframe request went back to the shared flag.
            Some(Decision::Retry) => SHARED.keyframe.swap(false, Ordering::Relaxed),
            None => match self.admit(params, frame.seq) {
                Admit::Detach => return Verdict::Detach,
                Admit::Skip => {
                    self.decided.insert(frame.seq, Decision::Skipped);
                    return Verdict::Continue;
                }
                Admit::Submit { idr } => idr,
            },
        };
        if let Some(engine) = &mut self.chroma {
            let accepted = engine.submit(frame, idr, false);
            if !accepted && idr {
                SHARED.keyframe.store(true, Ordering::Relaxed);
            }
            self.decided.insert(
                frame.seq,
                if accepted {
                    Decision::Submitted
                } else {
                    Decision::Skipped
                },
            );
            return Verdict::Continue;
        }
        let decision = self.submit(params, frame, input, idr, None);
        self.decided.insert(frame.seq, decision);
        Verdict::Continue
    }

    fn frame(&mut self, params: &SourceParams, frame: &Frame<'_>) -> Verdict {
        let idr = match self.decided.remove(&frame.seq) {
            Some(Decision::Submitted) => {
                if let Some(engine) = &mut self.chroma {
                    engine.submit(frame, false, true);
                    return Verdict::Continue;
                }
                if let Some(venc) = &self.venc {
                    let dts = i64::from(frame.seq);
                    if let Some(f) = venc.inflight.lock().unwrap().get_mut(&dts) {
                        f.end_us = Some(frame.event_us);
                    }
                    if let Err(e) = venc.get_ref().complete(dts) {
                        warn!("encoder complete seq={}: {e}", frame.seq);
                    }
                }
                return Verdict::Continue;
            }
            Some(Decision::Skipped) => return Verdict::Continue,
            Some(Decision::Retry) => SHARED.keyframe.swap(false, Ordering::Relaxed),
            // No progress callback for this frame: decide now.
            None => match self.admit(params, frame.seq) {
                Admit::Detach => return Verdict::Detach,
                Admit::Skip => return Verdict::Continue,
                Admit::Submit { idr } => idr,
            },
        };
        if let Some(engine) = &mut self.chroma {
            if !engine.submit(frame, idr, true) && idr {
                SHARED.keyframe.store(true, Ordering::Relaxed);
            }
            return Verdict::Continue;
        }
        if self.submit(params, frame, InputMode::Tracked, idr, Some(frame.event_us))
            == Decision::Retry
        {
            warn!("encoder input queue full, dropping frame seq={}", frame.seq);
        }
        Verdict::Continue
    }

    fn aborted(&mut self, frame: &Frame<'_>) {
        if let Some(engine) = &mut self.chroma {
            engine.aborted(frame.seq);
            self.decided.remove(&frame.seq);
            return;
        }
        if self.decided.remove(&frame.seq) == Some(Decision::Submitted) {
            if let Some(venc) = &self.venc {
                // Ok(false): its record is already on the way.
                if let Err(e) = venc.get_ref().abort(frame.seq.into()) {
                    warn!("encoder abort seq={}: {e}", frame.seq);
                }
            }
        }
    }

    fn stop(&mut self) {
        self.teardown();
        self.decided.clear();
    }
}

impl EncoderConsumer {
    fn admit(&mut self, params: &SourceParams, seq: u32) -> Admit {
        // Last client gone -> shut the encoder down. Checked under the
        // clients mutex so a concurrent open_stream either sees our
        // attachment still live or attaches a fresh consumer.
        {
            let mut table = SHARED.clients.lock().unwrap();
            if table.clients.is_empty() {
                table.encoder_attached = false;
                drop(table);
                self.teardown();
                return Admit::Detach;
            }
        }

        // The persisted EncoderConfig is one input to the resolver; re-run
        // it when the property changed (a client set_property).
        if self.config_rx.has_changed().unwrap_or(false) {
            let _ = self.config_rx.borrow_and_update();
            resolve_and_publish(&SHARED.clients.lock().unwrap());
        }

        // Retune. Bitrate and link_bound changes apply in place (no
        // pipeline reset); anything else rebuilds the channel at the same
        // geometry.
        if self.settings_rx.has_changed().unwrap_or(false) {
            let new = *self.settings_rx.borrow_and_update();
            let coding = new.codec.map(coding_of).unwrap_or(Coding::Avc);
            let levels = |kbps: u32| {
                encoder_level(
                    coding,
                    params.width * if self.chroma.is_some() { 2 } else { 1 },
                    params.encoder_height(),
                    (params.fps.0 * 10 / params.fps.1.max(1)) as i32,
                    10,
                    (kbps * 1000 * 17 / 16) as i32,
                )
                .ok()
            };
            // A bitrate change crossing a codec level needs fresh headers.
            let same_level = levels(new.bitrate_kbps).is_some()
                && levels(new.bitrate_kbps) == levels(self.current.bitrate_kbps);
            // A Chroma444 flip (a viewer turning it on or off) rebuilds — unless the source does not qualify, where both
            // sides are the same plain build.
            let eligible = chroma444::eligible(params);
            let runs = |s: EncoderSettings| EncoderSettings {
                chroma444: s.chroma444 && eligible,
                ..s
            };
            // Without a running channel (no common codec) any change is a
            // "rebuild", which is just bookkeeping then.
            let in_place = self.venc.is_some()
                && same_level
                && runs(EncoderSettings {
                    bitrate_kbps: new.bitrate_kbps,
                    link_bound: new.link_bound,
                    ..self.current
                }) == runs(new);
            if in_place {
                if new.bitrate_kbps == self.current.bitrate_kbps {
                    self.current = new;
                } else if let Some(venc) = &self.venc {
                    let result = reconfigure_bitrate(venc.get_ref(), new.bitrate_kbps);
                    match result {
                        Ok(()) => self.current = new,
                        Err(e) => {
                            warn!("in-place bitrate reconfigure failed: {e}");
                            // Still take the link_bound change; the
                            // bitrate stays marked stale for the next attempt.
                            self.current.link_bound = new.link_bound;
                        }
                    }
                }
            } else if let Err(e) = self.build(params, new) {
                warn!("encoder rebuild for {new:?} failed: {e:#}");
                return Admit::Detach;
            }
        }

        if self.current.codec.is_none() {
            return Admit::Skip;
        }

        // A client's queue still holds earlier frames: skip this one
        // ([`StreamHandle::set_backlogged`]). Before the bucket, so a
        // skipped frame never takes the keyframe request either: the IDR
        // lands on the next submitted frame.
        if SHARED.backlogged.load(Ordering::Relaxed) > 0 {
            trace!("skipped frame seq={seq} (a client is backlogged)");
            return Admit::Skip;
        }

        if self.venc.is_none() {
            return Admit::Detach; // build failed earlier
        }

        let frame_interval = Duration::from_micros(params.fps.1 * 1_000_000 / params.fps.0.max(1));
        match self.bucket.admit(
            Instant::now(),
            SHARED.out_bytes.load(Ordering::Relaxed),
            self.current.bitrate_kbps,
            frame_interval,
            self.current.link_bound,
            &SHARED.keyframe,
        ) {
            Some(idr) => Admit::Submit { idr },
            None => {
                trace!("skipped frame seq={seq} (output above the target)");
                Admit::Skip
            }
        }
    }

    /// Submit the capture buffer straight to the in-kernel encoder (single
    /// channel). The kernel copies frame `pts`/`dts` verbatim onto the
    /// resulting packet: `pts` carries the capture timestamp, `dts` the
    /// frame sequence number, which identifies a tracked frame (strictly
    /// increasing on the channel: a channel never outlives its capture
    /// session). A tracked frame holds its buffer until its record. On a
    /// full queue the keyframe request goes back to the shared flag.
    fn submit(
        &self,
        params: &SourceParams,
        frame: &Frame<'_>,
        input: InputMode,
        idr: bool,
        end_us: Option<i64>,
    ) -> Decision {
        let Some(venc) = &self.venc else {
            return Decision::Skipped;
        };
        if idr {
            if let Err(e) = venc.get_ref().request_idr() {
                warn!("request_idr failed: {e}");
            }
        }
        let mut desc = FrameDesc::new(
            params.width,
            params.encoder_height(),
            params.stride,
            params.height,
            self.frame_format(params),
            frame.fd.as_raw_fd(),
        );
        desc.pts = frame.ts_us;
        desc.dts = frame.seq.into();
        desc.input = input;
        // The record can only come after put_frame returns, but the hold
        // must be in place by then.
        venc.inflight.lock().unwrap().insert(
            desc.dts,
            Inflight {
                _hold: frame.hold(),
                end_us,
            },
        );
        let result = venc.get_ref().put_frame(&desc);
        if result.is_err() {
            venc.inflight.lock().unwrap().remove(&desc.dts);
        }
        let decision = match result {
            Ok(()) => {
                trace!("put_frame seq={} {input:?}", frame.seq);
                return Decision::Submitted;
            }
            Err(rk_kmpp::Error::QueueFull) => {
                debug!("encoder input queue full at seq={} ({input:?})", frame.seq);
                Decision::Retry
            }
            Err(e) => {
                warn!("put_frame failed for seq={} ({input:?}): {e}", frame.seq);
                Decision::Skipped
            }
        };
        if idr {
            SHARED.keyframe.store(true, Ordering::Relaxed);
        }
        decision
    }

    fn frame_format(&self, params: &SourceParams) -> FrameFormat {
        // start() already proved the conversion works.
        params.format.try_into().unwrap()
    }
}

/// End-to-packet latency of progressively submitted frames over a window,
/// logged at debug level.
#[derive(Default)]
struct LatencyStats {
    /// Capture end (DMA end) to the packet read, microseconds.
    end_to_pkt: Vec<u32>,
    /// Kernel: the update that completed the frame to the end of the encode.
    tail: Vec<u32>,
    /// Frames whose encode started before their capture ended.
    gated: u32,
    since: Option<Instant>,
}

impl LatencyStats {
    const WINDOW: Duration = Duration::from_secs(60);

    fn add(
        &mut self,
        end_us: Option<i64>,
        timing: Option<rk_kmpp::venc::InputTiming>,
        height: u32,
    ) {
        let now = Instant::now();
        let since = *self.since.get_or_insert(now);
        if let Some(end) = end_us {
            self.end_to_pkt
                .push((mono_us().saturating_sub(end)).clamp(0, u32::MAX as i64) as u32);
        }
        if let Some(t) = timing {
            self.tail.push(t.tail_us);
            if t.rows_start < height {
                self.gated += 1;
            }
        }
        if now.duration_since(since) >= Self::WINDOW {
            let pct = |v: &mut Vec<u32>| {
                if v.is_empty() {
                    return "-".to_string();
                }
                v.sort_unstable();
                let p = |q: f64| v[((v.len() - 1) as f64 * q) as usize] as f64 / 1000.0;
                format!("{:.2}/{:.2}/{:.2}", p(0.5), p(0.99), p(1.0))
            };
            let n = self.tail.len().max(1);
            debug!(
                "encoder latency (ms p50/p99/max, {} frames): end->pkt {} tail {} gated {:.1}%",
                self.tail.len(),
                pct(&mut self.end_to_pkt),
                pct(&mut self.tail),
                100.0 * self.gated as f64 / n as f64
            );
            *self = LatencyStats::default();
        }
    }
}

fn mono_us() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: plain out-parameter syscall wrapper.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000 + ts.tv_nsec as i64 / 1_000
}

/// Drain the kernel's output queue whenever the channel fd signals a packet,
/// fanning packets out to every stream client. A tracked frame's record
/// releases its capture buffer; one without bitstream (the frame was
/// aborted or dropped) is not sent. The Chroma444 carrier (`busy` set) carries a
/// tagged `dts` ([`chroma444::tag_dts`]) and releases its output set per
/// packet.
async fn drain_packets(
    venc: Arc<Channel>,
    codec: proto::VideoCodec,
    fps: (u64, u64),
    view: View,
    busy: Option<Arc<chroma444::SetBusy>>,
    height: u32,
) {
    let mut latency = LatencyStats::default();
    loop {
        let mut guard = match venc.readable().await {
            Ok(guard) => guard,
            Err(e) => {
                warn!("encoder drain poll failed: {e}");
                return;
            }
        };
        loop {
            let packet = match venc.get_ref().get_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    guard.clear_ready();
                    break;
                }
                Err(e) => {
                    warn!("get_packet failed: {e}");
                    return;
                }
            };

            // Reading the record means the encoder is done with the buffer.
            let tracked = venc.inflight.lock().unwrap().remove(&packet.dts());
            let seq = match &busy {
                Some(busy) => {
                    let (seq, set) = chroma444::untag_dts(packet.dts());
                    chroma444::release_set(busy, set);
                    seq
                }
                None => packet.dts().max(0) as u64,
            };
            if packet.is_discarded() {
                if view == View::Chroma444 {
                    request_packed_keyframe();
                }
                match packet.input_status() {
                    Some(InputStatus::Aborted) => {
                        debug!("frame dts={} aborted, not encoded", packet.dts())
                    }
                    status => warn!("frame dts={} not encoded: {status:?}", packet.dts()),
                }
                continue;
            }
            latency.add(
                tracked.as_ref().and_then(|f| f.end_us),
                packet.input_timing(),
                height,
            );
            drop(tracked);

            let keyframe = packet.is_intra();
            let stats = packet.enc_stats();
            SHARED
                .out_bytes
                .fetch_add(packet.len() as u64, Ordering::Relaxed);
            crate::media::auto_bitrate::abr_trace::encoded(packet.len());
            crate::media::auto_bitrate::abr_trace::enc_frame(packet.len(), stats.as_ref());
            trace!(
                timing = ?packet.input_timing(),
                "encoded packet pts={} dts={} size={} keyframe={}",
                packet.pts(),
                packet.dts(),
                packet.len(),
                keyframe
            );
            let encoded = EncodedPacket {
                codec,
                view,
                keyframe,
                ts_us: packet.pts(),
                seq,
                fps,
                data: packet.data().to_vec(),
            };
            // Copied out — drop the packet to release kernel ring space
            // before the (possibly slow) fan-out.
            drop(packet);
            let _ = SHARED.packets.send(Arc::new(encoded));
        }
    }
}

fn coding_of(codec: proto::VideoCodec) -> Coding {
    match codec {
        proto::VideoCodec::H264 => Coding::Avc,
        proto::VideoCodec::H265 => Coding::Hevc,
    }
}

// ---- KMPP channel configuration -------------------------------------------

// Hardware AQ/QBIAS tables sourced from rockchip-linux/mpp's mpi_enc_utils.c.
// The VEPU511 HEVC encoder requires HEVC-specific qbias values; running with
// uninitialised hw tables yields `RKV_ENC_INT_TIMEOUT_ERROR` /
// `RKV_ENC_INT_BUS_WRITE_ERROR` and a parameter-set-only stream with no slice
// NALUs.
static QBIAS_ARR_HEVC: [i32; 18] = [
    3, 6, 13, 171, 171, 171, 171, 3, 6, 13, 171, 171, 220, 171, 85, 85, 85, 85,
];
static QBIAS_ARR_AVC: [i32; 18] = [
    3, 6, 13, 683, 683, 683, 683, 3, 6, 13, 683, 683, 683, 683, 341, 341, 341, 341,
];
static AQ_THD: [i32; 16] = [0, 0, 0, 0, 3, 3, 5, 5, 8, 8, 8, 15, 15, 20, 25, 25];
static AQ_STEP_I_IPC: [i32; 16] = [-8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 5, 7, 7, 8];
static AQ_STEP_P_IPC: [i32; 16] = [-8, -7, -6, -5, -4, -2, -1, -1, 0, 2, 3, 4, 6, 8, 9, 10];
static AQ_RNGE_ARR: [i32; 10] = [5, 5, 10, 12, 12, 5, 5, 10, 12, 12];

/// Actual buffer geometry derived once from rk-vicap (unaligned; NV16/NV12 UV
/// follows at `stride * height`). Shared between config and per-frame
/// descriptors because HEVC reads `cfg->prep.ver_stride` while AVC reads
/// per-frame `ver_stride`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EncoderGeometry {
    pub width: u32,
    pub height: u32,
    pub hor_stride: u32,
    pub ver_stride: u32,
}

/// Lowest P-frame QP in minimal-bandwidth mode (see `encoder_cfg_setup`).
const MINIMAL_FQP_MIN_P: i32 = 24;

/// `MPP_ENC_RC_INTRA_REFRESH_ROW` (`rc:refresh_mode`) — sweep the forced-intra
/// band top to bottom. The column mode (1) is not used: in both
/// `hal_h264e_vepu511.c` and `hal_h265e_vepu511.c` it computes an asymmetric
/// right-bottom ROI coordinate (no `-1` on x, unlike y) and applies a band
/// overlap term that the row path has commented out, so it is clearly the
/// less-exercised of the two.
const REFRESH_MODE_ROW: u32 = 0;

/// Bounds on refresh timing; the configured refresh timing is well inside them,
/// the clamp guards the kernel against a future caller.
const SWEEP_SECS_MAX: u32 = 10;
const CYCLE_SECS_MAX: u32 = 60;

/// Gradual decoder refresh (intra refresh) geometry for one channel.
///
/// The encoder sweeps a band of forced-intra macroblock/CTU rows down the
/// frame, one step per frame, and emits a `recovery_point` SEI when each
/// sweep starts. That replaces the periodic IDR: with `rc:refresh_en` set,
/// `mpp_enc_refs.c` skips the CPB cleanup at the GOP boundary, so the only
/// IDRs left are the PLI-driven ones from `request_idr`. The intra cost of
/// a keyframe is still paid, but spread over `length` frames instead of
/// landing in one 5-10× per-frame-budget packet.
#[derive(Debug, Clone, Copy)]
struct RefreshPlan {
    /// `rc:refresh_num` — macroblock/CTU rows forced to intra per frame.
    num: u32,
    /// `rc:gop` — the refresh cycle length, *not* an IDR interval.
    gop: u32,
}

impl RefreshPlan {
    /// Derive a plan from the resolved settings plus the frame height and
    /// rate. `None` means "leave intra refresh off" — either it is disabled
    /// or the codec has no such thing.
    ///
    /// `height` must be the same value handed to `prep:height`: the kernel
    /// derives its own row count from `cfg->prep.height`, and if the two
    /// disagree the sweep and the `gop` sizing below disagree with it.
    ///
    /// The two `secs` inputs are clamped rather than trusted — a zero here
    /// would reach a kernel divide-by-zero (`mpp_enc_impl.c` divides by
    /// `refresh_num` without checking).
    fn new(
        codec: Coding,
        height: u32,
        fps: u32,
        timing: Option<RefreshTiming>,
    ) -> Option<RefreshPlan> {
        let timing = timing?;
        // Sweep granularity is the codec's block size, matching
        // `MPP_ALIGN(height, ctu) / ctu` in `mpp_enc_impl.c`.
        let ctu = match codec {
            Coding::Avc => 16,
            Coding::Hevc => 32,
            Coding::Mjpeg => return None,
        };
        let sweep_secs = timing.sweep_secs.clamp(1, SWEEP_SECS_MAX);
        let cycle_secs = timing.cycle_secs.clamp(1, CYCLE_SECS_MAX);

        let rows = height.div_ceil(ctu);
        let sweep_frames = (fps * sweep_secs).max(1);

        let num = rows.div_ceil(sweep_frames).max(1);
        let length = rows.div_ceil(num);
        // `gop` MUST come out strictly greater than `length`. The kernel
        // otherwise clamps `refresh_length` down to `gop`
        // (`mpp_enc_impl.c`), and the HAL's `refresh_idx = seq_idx % gop`
        // then keeps stepping the forced-intra band past the bottom of the
        // picture while the recovery-point SEI still advertises a completed
        // refresh — a stream that claims recovery points it never reaches.
        // This is also what makes a `cycle_secs` below `sweep_secs` mean
        // "sweep continuously" rather than "misconfigure the hardware".
        let gop = (fps * cycle_secs).max(length + 1);

        Some(RefreshPlan { num, gop })
    }
}

/// Encoder `prep:*` color enum values (matching `mpp_frame.h`) derived from
/// an abstract `ColorInfo`.
struct EncColorValues {
    /// `prep:colorrange` — `MppFrameColorRange`.
    range: i32,
    /// `prep:colorspace` — matrix coefficients, `MppFrameColorSpace`.
    matrix: i32,
    /// `prep:colorprim` — `MppFrameColorPrimaries`.
    primaries: i32,
    /// `prep:colortrc` — `MppFrameColorTransferCharacteristic`.
    transfer: i32,
}

/// `MppFrameColorTransferCharacteristic` sRGB (IEC 61966-2-1); the vendored
/// `color_trc` module lists only the values the vendor code names.
const TRC_IEC61966_2_1: i32 = 13;

/// Translate the codec-agnostic `ColorInfo` from the capture side into the
/// `prep:*` enum values the encoder writes into the VUI.
fn color_info_to_enc(color: ColorInfo) -> EncColorValues {
    let range = match color.range {
        ColorRange::Limited => rk_kmpp::types::ColorRange::Limited,
        ColorRange::Full => rk_kmpp::types::ColorRange::Full,
    } as i32;

    let (matrix, primaries, transfer) = match color.space {
        // The SDR transfer is signalled as sRGB (IEC 61966-2-1, VUI code
        // 13), not BT.709 / SMPTE 170M: the sources are PC desktops, and
        // macOS displays a BT.709-tagged video layer through a 1.961 gamma
        // while a canvas is taken as sRGB — measured on the 16-step grey
        // pattern in Chrome on macOS: 17/34/51 showed as 16/38/58 in the
        // <video> and exactly in the WebGL overlay. The curves are the same
        // for the encoder; the matrix stays the source's.
        //
        // The BT.601 sources get BT.709 (sRGB) primaries for the same reason:
        // a PC sends its sRGB desktop through the 601 matrix only. Tagged
        // SMPTE 170M, Chrome on macOS gamut-converted the <video> (pattern
        // red FF0000 showed as F62400, green 00FF00 as 41FA00, 008000 as
        // 1C7D00) while the overlay, which does not convert primaries,
        // showed them exactly.
        ColorSpace::Bt709 => (color_space::BT709, color_primaries::BT709, TRC_IEC61966_2_1),
        ColorSpace::Bt601_625 => (
            color_space::BT470BG,
            color_primaries::BT709,
            TRC_IEC61966_2_1,
        ),
        ColorSpace::Bt601_525 => (
            color_space::SMPTE170M,
            color_primaries::BT709,
            TRC_IEC61966_2_1,
        ),
        ColorSpace::Bt2020Ncl => (
            color_space::BT2020_NCL,
            color_primaries::BT2020,
            color_trc::BT2020_10,
        ),
    };

    EncColorValues {
        range,
        matrix,
        primaries,
        transfer,
    }
}

/// KMPP's SPS writers only consider picture size when raising a level,
/// and AVC even compares that size against its throughput column. Select
/// explicitly so 4K30 / 1080p120 are not advertised as AVC level 4.0.
/// Limits mirror h264e_sps.c / h265e_ps.c; AVC counts 16x16 macroblocks,
/// HEVC counts luma samples. Bitrate limits use Main tier / conservative
/// AVC limits, including the configured rate-control peak.
fn encoder_level(
    codec: Coding,
    width: u32,
    height: u32,
    fps_num: i32,
    fps_den: i32,
    peak_bps: i32,
) -> eyre::Result<i32> {
    let (size, limits): (u64, &[(i32, u64, u64, i32)]) = match codec {
        Coding::Avc => (
            u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16)),
            &[
                (40, 8192, 245760, 20000),
                (41, 8192, 245760, 50000),
                (42, 8704, 522240, 50000),
                (50, 22080, 589824, 135000),
                (51, 36864, 983040, 240000),
                (52, 36864, 2073600, 240000),
            ],
        ),
        Coding::Hevc => (
            u64::from(width) * u64::from(height),
            &[
                (120, 2228224, 66846720, 12000),
                (123, 2228224, 133693440, 20000),
                (150, 8912896, 267386880, 25000),
                (153, 8912896, 534773760, 40000),
                (156, 8912896, 1069547520, 60000),
                (183, 35651584, 2139095040, 120000),
                (186, 35651584, 4278190080, 240000),
            ],
        ),
        Coding::Mjpeg => {
            eyre::bail!("JPEG has no stream level");
        }
    };
    limits
        .iter()
        .find(|(_, max_size, max_rate, kbps)| {
            size <= *max_size
                && size * fps_num as u64 <= max_rate * fps_den as u64
                && i64::from(peak_bps) <= i64::from(*kbps) * 1000
        })
        .map(|(level, ..)| *level)
        .ok_or_else(|| eyre::eyre!("input geometry/rate exceeds supported codec levels"))
}

/// Size the output ring to one raw 4:2:0 frame (`w * h * 3 / 2`). The kernel
/// default (`w * h / 2`) overflows on high-entropy IDRs, dropping the frame
/// without updating RC and stalling output on retry IDRs.
fn venc_init(coding: Coding, w: u32, h: u32) -> VencInit {
    VencInit {
        buf_size: w * h * 3 / 2,
        ..VencInit::new(coding, w, h)
    }
}

/// Full encoder configuration for a freshly created channel.
fn encoder_cfg_setup(
    venc: &Venc,
    geom: EncoderGeometry,
    fmt: FrameFormat,
    codec: Coding,
    color: ColorInfo,
    settings: &EncoderSettings,
    fps: (u64, u64),
) -> eyre::Result<()> {
    let EncoderGeometry {
        width,
        height,
        hor_stride,
        ver_stride,
    } = geom;

    // FPS: rate control allocates state proportional to fps_num, so keep the
    // fraction small while still representing fractional rates (e.g.
    // 60000/1001 → 599/10).
    let fps_num = (fps.0 * 10 / fps.1.max(1)) as i32;
    let fps_den = 10;
    let bps_target = (settings.bitrate_kbps * 1000) as i32;
    let bps_max = bps_target * 17 / 16;
    let bps_min = bps_target * 15 / 16;

    let whole_fps = (fps_num / fps_den).max(1) as u32;
    let refresh = RefreshPlan::new(codec, height, whole_fps, settings.intra_refresh);
    // Without GDR: a client-requested periodic IDR interval, or 0 =
    // infinite GOP (keyframes only via request_idr).
    let gop_len = match refresh {
        Some(r) => r.gop as i32,
        None => settings
            .keyframe_interval_secs
            .map_or(0, |secs| (whole_fps * secs.max(1)) as i32),
    };
    info!(
        "[encoder_cfg_setup] {}x{} fmt={:?} codec={:?} color={:?} fps={}/{} bps_target={} bps_min={} bps_max={} hor_stride={} ver_stride={} gop={} refresh={:?}",
        width, height, fmt, codec, color, fps_num, fps_den,
        bps_target, bps_min, bps_max,
        hor_stride, ver_stride, gop_len, refresh
    );

    let cfg = venc.new_cfg()?;

    cfg.set_s32("codec:type", codec as i32)?;

    cfg.set_s32("prep:width", width as i32)?;
    cfg.set_s32("prep:height", height as i32)?;
    cfg.set_s32("prep:hor_stride", hor_stride as i32)?;
    cfg.set_s32("prep:ver_stride", ver_stride as i32)?;
    cfg.set_s32("prep:format", fmt as i32)?;

    // VUI color/range signalling embedded into the SPS. The encoder writes
    // these in its codec layer (`h264e_sps.c` / `h265e_ps.c`), independent
    // of the VEPU511 HAL, so it works identically for H.264 and H.265.
    // VUI is enabled by default in both codecs; we only populate the fields.
    //
    // Because we always set a color description (primaries/transfer/matrix),
    // `video_signal_type_present` is raised, so `video_full_range_flag` is
    // emitted explicitly even for limited range (as 0) rather than left to
    // the decoder's default.
    let cv = color_info_to_enc(color);
    cfg.set_s32("prep:colorrange", cv.range)?;
    cfg.set_s32("prep:colorspace", cv.matrix)?;
    cfg.set_s32("prep:colorprim", cv.primaries)?;
    cfg.set_s32("prep:colortrc", cv.transfer)?;

    // AVBR deliberately under-fills (~0.7–0.9x target) because its motion
    // factor scales `bps_max` and overshoots raise QP faster than it recovers;
    // the auto-bitrate controller's headroom relies on this, whereas CBR/VBR
    // fill >= 1.0x and stall on shrinking links.
    cfg.set_s32("rc:mode", RcMode::Avbr as i32)?;
    cfg.set_u32("rc:max_reenc_times", 0)?;
    cfg.set_u32("rc:drop_mode", 0)?; // MPP_ENC_RC_DROP_FRM_DISABLED
    cfg.set_u32("rc:drop_thd", 20)?;
    cfg.set_u32("rc:drop_gap", 1)?;

    cfg.set_s32("rc:fps_in_flex", 0)?;
    cfg.set_s32("rc:fps_in_num", fps_num)?;
    cfg.set_s32("rc:fps_in_denom", fps_den)?;
    cfg.set_s32("rc:fps_out_flex", 0)?;
    cfg.set_s32("rc:fps_out_num", fps_num)?;
    cfg.set_s32("rc:fps_out_denom", fps_den)?;

    cfg.set_s32("rc:bps_target", bps_target)?;
    cfg.set_s32("rc:bps_max", bps_max)?;
    cfg.set_s32("rc:bps_min", bps_min)?;

    // QP. rc:fqp_* bound the frame QP the rate model picks, rc:qp_* the
    // hardware's block QP (AQ). Outside auto mode the vendor defaults
    // (mpi_enc_utils.c): frames up to 45, blocks 51.
    let (fqp_max, qp_max) = match qp_cap(codec, settings.auto_bitrate) {
        Some(cap) => (cap, cap),
        None => (45, 51),
    };
    cfg.set_s32("rc:qp_init", -1)?;
    cfg.set_s32("rc:qp_max", qp_max)?;
    cfg.set_s32("rc:qp_min", 10)?;
    cfg.set_s32("rc:qp_max_i", qp_max)?;
    cfg.set_s32("rc:qp_min_i", 10)?;
    cfg.set_s32("rc:qp_ip", 2)?;
    cfg.set_s32("rc:fqp_min_i", 10)?;
    cfg.set_s32("rc:fqp_max_i", fqp_max)?;
    // Minimal bandwidth: floor P-frame QP so AVBR does not spend bits refining
    // a static screen; keyframes stay at 10 for sharpness.
    let fqp_min_p = if settings.auto_bitrate {
        10
    } else {
        MINIMAL_FQP_MIN_P
    };
    cfg.set_s32("rc:fqp_min_p", fqp_min_p)?;
    cfg.set_s32("rc:fqp_max_p", fqp_max)?;

    cfg.set_s32("rc:gop", gop_len)?;

    // Intra refresh. `refresh_num` must be ≥ 1: the kernel divides by it
    // without checking (`mpp_enc_impl.c`).
    if let Some(r) = refresh {
        cfg.set_u32("rc:refresh_en", 1)?;
        cfg.set_u32("rc:refresh_mode", REFRESH_MODE_ROW)?;
        cfg.set_u32("rc:refresh_num", r.num)?;
    } else {
        cfg.set_u32("rc:refresh_en", 0)?;
    }

    match codec {
        Coding::Avc => {
            cfg.set_s32("h264:profile", 100)?; // High profile
            cfg.set_s32(
                "h264:level",
                encoder_level(codec, width, height, fps_num, fps_den, bps_max)?,
            )?;
            cfg.set_s32("h264:cabac_en", 1)?;
            cfg.set_s32("h264:cabac_idc", 0)?;
            cfg.set_s32("h264:trans8x8", 1)?;
            // Constrained intra prediction — mandatory whenever intra
            // refresh is on, and not implied by `rc:refresh_en`. Without
            // it the refreshed band predicts from neighbours that have not
            // been refreshed yet, so the recovery point the SEI advertises
            // is a lie and a decoder starting there gets drifting garbage
            // with no error signalled anywhere.
            cfg.set_s32("h264:const_intra", refresh.is_some() as i32)?;
        }
        Coding::Hevc => {
            // Main profile (MPP_PROFILE_HEVC_MAIN). kmpp copies this verbatim
            // into general_profile_idc and defaults it to 0, which leaves the
            // PTL as idc 0 + compat flags {0, 2}; hardware decoders (VAAPI,
            // VideoToolbox) reject that and drop every frame.
            cfg.set_s32("h265:profile", 1)?;
            cfg.set_s32("h265:tier", 0)?; // Main tier
            cfg.set_s32(
                "h265:level",
                encoder_level(codec, width, height, fps_num, fps_den, bps_max)?,
            )?;
            // Required to avoid hardware encoder timeout — VEPU511 reads this
            // even when the value is the default 0.
            cfg.set_s32("h265:diff_cu_qp_delta_depth", 0)?;
            // On VEPU511 both PPS and HAL csip_flag are wired; other VEPU cores
            // in kmpp lack the H.265 register half.
            cfg.set_s32("h265:const_intra", refresh.is_some() as i32)?;
        }
        Coding::Mjpeg => {}
    }

    // Hardware AQ/QBIAS tables (required for VEPU511 HEVC to avoid timeouts);
    // warn on size mismatch to degrade gracefully.
    let qbias: &[i32] = match codec {
        Coding::Avc => &QBIAS_ARR_AVC,
        _ => &QBIAS_ARR_HEVC,
    };
    for (name, arr) in [
        ("hw:aq_thrd_i", &AQ_THD[..]),
        ("hw:aq_thrd_p", &AQ_THD[..]),
        ("hw:aq_step_i", &AQ_STEP_I_IPC[..]),
        ("hw:aq_step_p", &AQ_STEP_P_IPC[..]),
        ("hw:aq_rnge_arr", &AQ_RNGE_ARR[..]),
        ("hw:qbias_arr", qbias),
    ] {
        if let Err(e) = cfg.set_struct_s32s(name, arr) {
            warn!("[encoder_cfg_setup] {name}: {e}");
        }
    }

    venc.set_cfg(&cfg).wrap_err("MPP_ENC_SET_CFG")?;

    venc.set_header_mode(HeaderMode::EachIdr)?;
    debug!("[encoder_cfg_setup] done");
    Ok(())
}

/// Auto-mode QP ceiling (applied once per channel; frame and block caps must
/// match or AQ pushes blocks above the frame QP). Below this quality bar,
/// [`auto_bitrate::OutputBucket`] skips input frames instead of letting
/// per-frame quality degrade further.
fn qp_cap(codec: Coding, auto_bitrate: bool) -> Option<i32> {
    if !auto_bitrate {
        return None;
    }
    match codec {
        Coding::Avc | Coding::Hevc => Some(36),
        Coding::Mjpeg => None,
    }
}

/// Update only RC bitrate fields in place (avoids the stall from re-applying
/// AQ/QBIAS and header mode).
fn reconfigure_bitrate(venc: &Venc, bitrate_kbps: u32) -> rk_kmpp::Result<()> {
    let bps_target = (bitrate_kbps * 1000) as i32;
    let bps_max = bps_target * 17 / 16;
    let bps_min = bps_target * 15 / 16;
    let cfg = venc.new_cfg()?;
    cfg.set_s32("rc:bps_target", bps_target)?;
    cfg.set_s32("rc:bps_max", bps_max)?;
    cfg.set_s32("rc:bps_min", bps_min)?;
    venc.set_cfg(&cfg)?;
    info!(
        "[reconfigure_bitrate] bps_target={bps_target} bps_min={bps_min} bps_max={bps_max} (in-place, no pipeline reset)"
    );
    Ok(())
}
