// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared encoding policy, independent of hardware.
use crate::config;
use leafkvm_common::proto;

/// Decode capabilities and timing requirements of a connected viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRequirements {
    /// For logs: "webrtc", "rustdesk", "recording", ...
    pub label: &'static str,
    /// Codecs this client can decode. Empty = any.
    pub codecs: Vec<proto::VideoCodec>,
    /// Whether the client's decoder handles gradual decoder refresh
    /// (recovery-point SEI instead of periodic IDRs). Browsers do; some
    /// consumers (e.g. naive recorders) need real keyframes.
    pub supports_intra_refresh: bool,
    /// Needs an IDR at least this often (e.g. recording wants seekable
    /// segments). None = infinite GOP is fine; the client can still ask
    /// for one-shot IDRs via its stream handle.
    pub keyframe_interval_secs: Option<u32>,
    /// The client reconstructs the double-width Haar Chroma444 carrier.
    pub supports_chroma444: bool,
}

/// Gradual-decoder-refresh timing (one sweep within each cycle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshTiming {
    pub sweep_secs: u32,
    pub cycle_secs: u32,
}

/// The concrete configuration the encoder runs. Produced only by
/// [`resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSettings {
    /// None = the clients have no codec in common: no channel runs and
    /// every frame is dropped until a resolve finds one.
    pub codec: Option<proto::VideoCodec>,
    pub bitrate_kbps: u32,
    /// `bitrate_kbps` comes from the BWE-driven controller (capped by the
    /// configured bitrate) rather than being the configured fixed rate.
    pub auto_bitrate: bool,
    /// Some = GDR sweep instead of periodic IDRs.
    pub intra_refresh: Option<RefreshTiming>,
    /// Some = periodic IDR every n seconds; None = infinite GOP (keyframes
    /// only on request). Ignored while `intra_refresh` is on.
    pub keyframe_interval_secs: Option<u32>,
    /// `bitrate_kbps` is the auto-bitrate target below the configured
    /// bitrate, i.e. set by the link: the encoder holds its output to it
    /// (the encoder output bucket). Applied in place.
    pub link_bound: bool,
    /// Chroma444 is enabled, every client supports it, and the mode is
    /// BEST_EXPERIENCE (never in MINIMAL_BANDWIDTH). It runs if the
    /// capture session also qualifies; stream_info reports the outcome.
    pub chroma444: bool,
}

impl EncoderSettings {
    /// Used only to seed the settings watch before the first resolve.
    pub(super) fn fallback() -> Self {
        EncoderSettings {
            codec: Some(proto::VideoCodec::H264),
            bitrate_kbps: 5_000,
            auto_bitrate: false,
            intra_refresh: None,
            keyframe_interval_secs: None,
            link_bound: false,
            chroma444: false,
        }
    }
}

/// Intra-refresh timing in BEST_EXPERIENCE: a 1 s sweep every 2 s.
const REFRESH_TIMING: RefreshTiming = RefreshTiming {
    sweep_secs: 1,
    cycle_secs: 2,
};

/// Resolve the active clients' requirements plus the persisted
/// `EncoderConfig` into one concrete encoder configuration. `auto_tier`
/// is the BWE controller's tier under a ceiling
/// ([`crate::media::auto_bitrate::capped_tier_kbps`]) and
/// `estimate_driven` whether that tier comes from measured estimates
/// (`auto_bitrate::estimate_driven`); parameters so the policy is
/// testable without the controller.
///
/// Open: a recorder needing seekable segments forces periodic IDRs only
/// when GDR is off (MINIMAL_BANDWIDTH); whether recording should instead
/// cut segments at recovery points is undecided.
pub(super) fn resolve(
    clients: &[&StreamRequirements],
    config: &proto::EncoderConfig,
    auto_tier: impl FnOnce(u32) -> u32,
    estimate_driven: bool,
) -> EncoderSettings {
    let best_experience = config::best_experience(config);
    let codec = match proto::EncoderCodec::try_from(config.codec).unwrap_or_default() {
        proto::EncoderCodec::H264 => Some(proto::VideoCodec::H264),
        proto::EncoderCodec::H265 => Some(proto::VideoCodec::H265),
        proto::EncoderCodec::Auto => [proto::VideoCodec::H265, proto::VideoCodec::H264]
            .into_iter()
            .find(|codec| {
                clients
                    .iter()
                    .all(|c| c.codecs.is_empty() || c.codecs.contains(codec))
            }),
    };
    let (min_kbps, max_kbps) = (*config::BITRATE_KBPS.start(), *config::BITRATE_KBPS.end());
    let ceiling = config.bitrate_kbps.clamp(min_kbps, max_kbps);
    let tier = best_experience.then(|| auto_tier(ceiling));
    let bitrate_kbps = tier.map_or(ceiling, |t| t.clamp(min_kbps, ceiling));
    let link_bound = tier.is_some_and(|t| t < ceiling) && estimate_driven;

    // GDR runs in BEST_EXPERIENCE when all clients support it; the refresh
    // sweep maintains a bitrate floor on static screens, where an infinite GOP
    // alone would let GoogCC's estimate (capped near 1.5x observed rate,
    // pacer at 1.1x) collapse and queue the next motion burst.
    let intra_refresh = Some(REFRESH_TIMING)
        .filter(|_| best_experience && clients.iter().all(|c| c.supports_intra_refresh));

    let keyframe_interval_secs = if intra_refresh.is_some() {
        None
    } else {
        clients
            .iter()
            .filter_map(|c| c.keyframe_interval_secs)
            .min()
    };

    // Packed 444 has no ordinary-view fallback. Every viewer must support
    // the layout and the selected codec, including with an explicit codec.
    let chroma444 = best_experience
        && config.chroma444
        && !clients.is_empty()
        && clients.iter().all(|c| {
            c.supports_chroma444
                && codec.is_some_and(|codec| c.codecs.is_empty() || c.codecs.contains(&codec))
        });

    EncoderSettings {
        codec,
        bitrate_kbps,
        auto_bitrate: best_experience,
        intra_refresh,
        keyframe_interval_secs,
        link_bound,
        chroma444,
    }
}
