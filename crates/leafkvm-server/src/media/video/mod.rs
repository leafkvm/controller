// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Video capture & encode.
//!
//! The whole subsystem sits behind the `device` cargo feature (default-on)
//! so the daemon builds and runs on a development PC without the Rockchip
//! kernel drivers (`--no-default-features`). This file is the seam: real
//! implementations with the feature, inert stubs without — call sites in
//! http/dispatch/main/webrtc never need their own cfg.
//!
//! Architecture (feature on):
//!   - [`bridge`]: one supervised task following the HDMI bridge daemon on
//!     D-Bus (video report, audio, receiver status), which also hands it the
//!     EDID and the receiver configuration.
//!   - [`source`]: one supervised task owning the MIPI CSI-2 receiver
//!     (rk-vicap) and negotiating each stream with the bridge;
//!     demand-driven, fans frames (progressively) out to attached
//!     `FrameConsumer`s.
//!   - [`encoder`]: THE stream encoder (single instance) as one consumer;
//!     stream clients (WebRTC, RustDesk, recording, ...) open handles
//!     carrying their requirements, the manager resolves them into one
//!     encoder configuration and retunes live.
//!   - [`chroma444`]: the encoder's optional 4:4:4 mode — a CPU Haar split into
//!     a single double-width NV12 carrier.
//!   - [`screenshot`]: one-shot ad-hoc MJPEG encoder as another consumer.
//!   - [`preview`]: raw DMA-BUF hand-off to the on-device GUI as a third.
//!   - [`repeat`]: the source's shrink stage for HDMI pixel repetition
//!     (only while the bridge reports it).
//!   - [`edid`]: two more supervised tasks — one watching the VGA
//!     converter's detect switch, one resolving edid_config against it
//!     and pushing the active input's EDID to the receiver, what the
//!     source machine reads to pick its output mode.
//!
//! The audio capture subsystem (`crate::media::audio`) lives outside this module
//! but behind the same feature — it follows [`bridge`]'s audio report.

#[cfg(feature = "device")]
pub(crate) mod bridge;
#[cfg(feature = "device")]
mod chroma444;
#[cfg_attr(not(feature = "device"), allow(dead_code))]
pub(crate) mod edid;
#[cfg(feature = "device")]
mod encoder;
#[cfg(feature = "device")]
mod ocr;
#[cfg(feature = "device")]
mod ocr_install;
#[cfg(feature = "device")]
mod preview;
#[cfg(feature = "device")]
mod repeat;
#[cfg(feature = "device")]
mod screenshot;
#[cfg(feature = "device")]
mod settings;
#[cfg(feature = "device")]
mod source;
#[cfg(any(feature = "device", test))]
mod yuv;

/// Where the OCR models are and when they unload (see `ocr.rs`).
#[cfg_attr(not(feature = "device"), allow(dead_code))]
pub struct OcrSettings {
    pub models: std::path::PathBuf,
    /// Unused this long, the models are unloaded.
    pub idle_unload: std::time::Duration,
}

/// Why an OCR request was not answered.
#[cfg_attr(not(feature = "device"), allow(dead_code))]
pub enum OcrError {
    /// The request itself is wrong; the client can fix it.
    Invalid(String),
    /// The models are not (all) there; the detail says which are missing.
    NotInstalled(String),
    /// The models are being installed.
    Installing,
    /// Something else is in the way (an install already running).
    Busy(String),
    Failed(color_eyre::eyre::Report),
}

impl From<color_eyre::eyre::Report> for OcrError {
    fn from(e: color_eyre::eyre::Report) -> Self {
        Self::Failed(e)
    }
}

#[cfg(feature = "device")]
pub use real::*;
#[cfg(not(feature = "device"))]
pub use stub::*;

#[cfg(feature = "device")]
mod real {
    use color_eyre::eyre;
    use leafkvm_common::proto;
    use tokio_util::sync::CancellationToken;

    use crate::properties::{Bus, PropertySource, Registry};

    pub use super::encoder::{open_stream, EncodedPacket, StreamHandle, StreamRequirements, View};

    /// One-time setup; must run before spawning video tasks or handling requests.
    pub fn init(registry: &mut Registry) {
        // Seed the firmware EDIDs into the file store before any selection can
        // resolve against them (the file store is already initialized).
        super::edid::seed_builtins();
        super::source::init();
        registry.register(Box::new(super::source::InputStateSource));
        registry.register(Box::new(super::ocr_install::InstallStateSource));
        registry.register(Box::new(super::edid::ActiveInputSource));
        registry.register(Box::new(StreamInfoSource));
        registry.register(Box::new(AutoBitrateStatusSource));
    }

    /// Supervised bridge-daemon follower (fatal like the source, which
    /// depends on it).
    pub async fn run_bridge(shutdown: CancellationToken) -> eyre::Result<()> {
        super::bridge::run(shutdown).await
    }

    /// Supervised video-source task (fatal: on the device, losing the
    /// capture monitor means the KVM is broken).
    pub async fn run_source(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
        super::source::run(bus, shutdown).await
    }

    /// Supervised EDID applier: resolves the active input and pushes its
    /// EDID to the receiver at boot and on every edid_config / VGA-detect
    /// change; publishes `active_video_input`.
    pub async fn run_edid(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
        super::edid::run(bus, shutdown).await
    }

    pub async fn run_vga_detect(shutdown: CancellationToken) -> eyre::Result<()> {
        super::edid::run_vga_detect(shutdown).await
    }

    /// Grab the current video input as a JPEG (ad-hoc MJPEG hardware
    /// encode). `quality` = validated `jpeg:q_factor`; None = default.
    pub async fn screenshot_jpeg(quality: Option<u8>) -> eyre::Result<Vec<u8>> {
        super::screenshot::capture_jpeg(quality).await
    }

    /// Grab the current video input as a PNG (raw frame, CPU convert +
    /// encode).
    /// Starts the OCR model thread (the models load on first use).
    pub fn init_ocr(settings: super::OcrSettings) {
        super::ocr::init(settings);
    }

    /// Captures the current frame for OCR; see `ocr.rs`.
    pub async fn ocr_snapshot(
        quality: Option<u8>,
    ) -> Result<proto::OcrSnapshotResponse, super::OcrError> {
        super::ocr::snapshot(quality).await
    }

    /// The OCR snapshot's frame as JPEG.
    pub fn ocr_snapshot_image(id: &str) -> Result<Vec<u8>, super::OcrError> {
        super::ocr::snapshot_image(id)
    }

    /// Starts downloading the OCR models; see `ocr_install.rs`.
    pub async fn start_ocr_install(base_url: &str) -> Result<(), super::OcrError> {
        super::ocr_install::start(base_url).await
    }

    pub async fn cancel_ocr_install() {
        super::ocr_install::cancel().await
    }

    pub async fn remove_ocr_models() -> eyre::Result<()> {
        super::ocr_install::remove().await
    }

    /// Mirrors `ocr_install_state` onto the bus.
    pub async fn run_ocr_install_state(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
        super::ocr_install::run(bus, shutdown).await
    }

    /// Reads the text of a region of a snapshot or of a client's image.
    pub async fn ocr(request: proto::OcrRequest) -> Result<proto::OcrResponse, super::OcrError> {
        super::ocr::read(request).await
    }

    pub async fn screenshot_png() -> eyre::Result<Vec<u8>> {
        super::screenshot::capture_png().await
    }

    /// `set_video_socket`: raw-frame preview for the on-device GUI.
    pub fn set_preview_socket(path: Option<String>) -> eyre::Result<()> {
        super::preview::set_socket(path)
    }

    /// Re-run requirements resolution and retune the running encoder.
    pub fn retune() {
        super::encoder::retune();
    }

    /// The encoder's resolved bitrate, kbps (one watch borrow; for per-packet
    /// readers that need nothing else of [`stream_info`]).
    pub fn bitrate_kbps() -> u32 {
        super::encoder::current_settings().bitrate_kbps
    }

    /// The `stream_info` read-only property: what the encoder is running
    /// for the current stream clients. The encoding fields stay unset while
    /// no channel exists: the resolved settings only describe what a stream
    /// would use.
    pub fn stream_info() -> proto::StreamInfo {
        let settings = super::encoder::current_settings();
        let state = match settings.codec {
            Some(_) => proto::StreamState::Ok,
            None => proto::StreamState::NoCommonCodec,
        };
        let mut info = proto::StreamInfo {
            viewers: super::encoder::viewers(),
            state: state as i32,
            ..Default::default()
        };
        let run_state = super::encoder::run_state();
        if run_state != super::encoder::RunState::Off {
            info.codec = settings.codec.map(|codec| codec as i32);
            info.bitrate_kbps = settings.bitrate_kbps;
            info.auto_bitrate = settings.auto_bitrate;
            info.chroma444 = run_state == super::encoder::RunState::Chroma444;
            info.intra_refresh = settings.intra_refresh.is_some();
        }
        info
    }

    /// `stream_info` for the property registry (read-only, runtime).
    struct StreamInfoSource;

    impl PropertySource for StreamInfoSource {
        fn number(&self) -> u32 {
            proto::property::Prop::StreamInfo(Default::default()).number()
        }
        fn current(&self) -> Option<proto::property::Prop> {
            Some(proto::property::Prop::StreamInfo(stream_info()))
        }
    }

    /// `auto_bitrate_status` (read-only, lazy): sampled on demand while the
    /// connection stats panel is open.
    struct AutoBitrateStatusSource;

    impl PropertySource for AutoBitrateStatusSource {
        fn number(&self) -> u32 {
            proto::property::Prop::AutoBitrateStatus(Default::default()).number()
        }
        fn lazy(&self) -> bool {
            true
        }
        fn current(&self) -> Option<proto::property::Prop> {
            let settings = super::encoder::current_settings();
            let run_state = super::encoder::run_state();
            if run_state == super::encoder::RunState::Off || !settings.auto_bitrate {
                return Some(proto::property::Prop::AutoBitrateStatus(Default::default()));
            }
            Some(proto::property::Prop::AutoBitrateStatus(
                crate::media::auto_bitrate::status(settings.bitrate_kbps),
            ))
        }
    }

    /// Supervised task broadcasting `stream_info` whenever the resolved
    /// encoder settings change (client set_property,
    /// auto-bitrate tier moves, client set joins/leaves), the client count
    /// changes, or the encoder or Chroma444 starts/stops.
    pub async fn run_stream_info(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
        let mut settings = super::encoder::subscribe_settings();
        let mut run_state = super::encoder::subscribe_run_state();
        let mut viewers = super::encoder::subscribe_viewers();
        loop {
            let changed = tokio::select! {
                _ = shutdown.cancelled() => return Ok(()),
                r = settings.changed() => r,
                r = run_state.changed() => r,
                r = viewers.changed() => r,
            };
            if changed.is_err() {
                return Ok(()); // senders are static; unreachable
            }
            // Mark every watch seen: a viewer join/leave bumps the viewer
            // count and the settings back to back, which is one update.
            settings.borrow_and_update();
            run_state.borrow_and_update();
            viewers.borrow_and_update();
            bus.property(proto::property::Prop::StreamInfo(stream_info()));
        }
    }
}

#[cfg(not(feature = "device"))]
mod stub {
    use std::sync::Arc;

    use color_eyre::eyre;
    use leafkvm_common::proto;
    use tokio::sync::broadcast;

    use crate::properties::Registry;

    const UNAVAILABLE: &str = "server built without video support";

    pub fn init(_registry: &mut Registry) {
        // Even without the capture pipeline the EDID file store is live and a
        // client can select an entry, so the firmware defaults are seeded here
        // too (no-op if the store initialized without this call).
        super::edid::seed_builtins();
    }

    pub async fn screenshot_jpeg(_quality: Option<u8>) -> eyre::Result<Vec<u8>> {
        Err(eyre::eyre!(UNAVAILABLE))
    }

    pub fn init_ocr(_settings: super::OcrSettings) {}

    pub async fn ocr_snapshot(
        _quality: Option<u8>,
    ) -> Result<proto::OcrSnapshotResponse, super::OcrError> {
        Err(super::OcrError::Failed(eyre::eyre!(UNAVAILABLE)))
    }

    pub fn ocr_snapshot_image(_id: &str) -> Result<Vec<u8>, super::OcrError> {
        Err(super::OcrError::Failed(eyre::eyre!(UNAVAILABLE)))
    }

    pub async fn start_ocr_install(_base_url: &str) -> Result<(), super::OcrError> {
        Err(super::OcrError::Failed(eyre::eyre!(UNAVAILABLE)))
    }

    pub async fn cancel_ocr_install() {}

    pub async fn remove_ocr_models() -> eyre::Result<()> {
        Err(eyre::eyre!(UNAVAILABLE))
    }

    pub async fn ocr(_request: proto::OcrRequest) -> Result<proto::OcrResponse, super::OcrError> {
        Err(super::OcrError::Failed(eyre::eyre!(UNAVAILABLE)))
    }

    pub async fn screenshot_png() -> eyre::Result<Vec<u8>> {
        Err(eyre::eyre!(UNAVAILABLE))
    }

    pub fn set_preview_socket(_path: Option<String>) -> eyre::Result<()> {
        Err(eyre::eyre!(UNAVAILABLE))
    }

    pub fn retune() {}

    /// Stub bitrate: only read by the realtime transport's trace, which
    /// never gets a stream in stub builds.
    pub fn bitrate_kbps() -> u32 {
        0
    }

    // Mirrors of the real stream-client API so the WebRTC / WebSocket
    // media paths compile unchanged; `open_stream` always fails, so the
    // handle types are never constructed.

    #[allow(dead_code)]
    #[derive(Debug, Clone)]
    pub struct StreamRequirements {
        pub label: &'static str,
        pub codecs: Vec<proto::VideoCodec>,
        pub supports_intra_refresh: bool,
        pub keyframe_interval_secs: Option<u32>,
        pub supports_chroma444: bool,
    }

    #[allow(dead_code)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum View {
        Single,
        Chroma444,
    }

    #[allow(dead_code)]
    #[derive(Debug)]
    pub struct EncodedPacket {
        pub codec: proto::VideoCodec,
        pub view: View,
        pub keyframe: bool,
        pub ts_us: i64,
        pub seq: u64,
        pub fps: (u64, u64),
        pub data: Vec<u8>,
    }

    pub struct StreamHandle;

    #[allow(dead_code)]
    impl StreamHandle {
        pub async fn recv(&mut self) -> Result<Arc<EncodedPacket>, broadcast::error::RecvError> {
            std::future::pending().await
        }
        pub fn request_keyframe(&self) {}
        pub fn set_backlogged(&mut self, _on: bool) {}
    }

    pub fn open_stream(_requirements: StreamRequirements) -> eyre::Result<StreamHandle> {
        Err(eyre::eyre!(UNAVAILABLE))
    }
}
