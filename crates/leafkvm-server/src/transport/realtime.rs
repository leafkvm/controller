// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Realtime WebSocket media plane (`GET /api/rt`, `realtime.proto`).
//!
//! Because TCP hides packet loss and `send().await` only reflects kernel
//! buffering, every media frame carries a contiguous `seq` and clients ack
//! cumulatively. [`AckLedger`] estimates in-flight backlog and feeds [`ws_bwe`]
//! (in `BEST_EXPERIENCE`). Below rate adaptation:
//!
//!   1. Input backpressure (`> BACKLOG_DELAY`): pauses shared encoder input
//!      without breaking the reference chain.
//!   2. Output gating (`> STALL_DELAY`): stops holding back the shared encoder,
//!      withholds frames for this client, and resumes on an IDR once cleared.
//!
//! Audio packets are dropped rather than queued behind congestion. Liveness
//! uses WebSocket pings every [`PING_INTERVAL`] and [`SILENCE_TIMEOUT`]. The
//! writer runs in a separate task over an unbounded channel (bounded by
//! [`AckLedger`] gating) so slow sends do not block ACK processing.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{self, WebSocket};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt as _, StreamExt as _};
use leafkvm_common::proto::{self, rt_client_message, rt_server_message};
use prost::Message as _;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

use super::ws_bwe::{self, WsBwe};
use crate::media::{audio, video};

/// Audio packets are dropped whenever more than this is already in flight
/// (or the queue is backlogged), so audio never sits behind video.
const AUDIO_INFLIGHT_MAX: usize = 64 * 1024;
/// Sliding window for the base-RTT estimate (minimum ack RTT seen). Kept
/// long so bufferbloat during an episode doesn't drag the baseline up.
const RTT_WINDOW: Duration = Duration::from_secs(30);
/// Queueing delay threshold for input backpressure (and for resuming from gating).
const BACKLOG_DELAY: Duration = Duration::from_millis(100);
/// Queueing delay above which the client is treated as stalled (e.g. a
/// background tab that still answers pings but stops acking): releases shared
/// encoder backpressure so other viewers are not stalled, and withholds frames
/// instead. Sized above one large scene-change frame's transfer on a slow link.
const STALL_DELAY: Duration = Duration::from_secs(2);
/// Server WebSocket ping cadence; browsers answer pings on their own. The
/// pong round trip also feeds the base RTT ([`AckLedger::base_rtt`]) for
/// [`ws_bwe`]; at a few bytes per second that costs nothing.
const PING_INTERVAL: Duration = Duration::from_secs(1);
/// Nothing received for this long (ten missed pongs): the client is gone.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(10);

/// Bridge one upgraded WebSocket into a realtime session. Returning drops
/// the media handles (deregistering from the shared encoder / audio
/// capture, releasing any backpressure) and the writer channel, which
/// ends the writer task. `revoked` is the caller's token being revoked,
/// which ends the session too.
pub async fn run(socket: WebSocket, revoked: CancellationToken) {
    let (sink, mut stream) = socket.split();
    let (out_tx, out_rx) = mpsc::unbounded_channel::<ws::Message>();
    tokio::spawn(write_loop(sink, out_rx));

    let mut ledger = AckLedger::new();
    let mut video_sub: Option<VideoSub> = None;
    let mut audio_sub: Option<audio::AudioHandle> = None;
    // Housekeeping cadence: silence check and backpressure (both need to
    // run even when no packets flow).
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The first ping one interval in: a pong taken during connection setup
    // reads ~15 ms and, as the only base RTT sample, would hide the
    // subscribe IDR's serialization (its dispersion sample read zero).
    let mut ping =
        tokio::time::interval_at(tokio::time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_heard = Instant::now();
    // (payload, send time) of the latest ping; the pong echoes the payload,
    // so a late pong of an older ping is not credited to it.
    let mut ping_sent: Option<(u64, Instant)> = None;
    let mut ping_id = 0u64;

    loop {
        tokio::select! {
            _ = revoked.cancelled() => {
                info!("realtime session closed: its access token was revoked");
                return;
            }
            msg = stream.next() => {
                if matches!(msg, Some(Ok(_))) {
                    last_heard = Instant::now();
                }
                match msg {
                    Some(Ok(ws::Message::Binary(bytes))) => {
                        handle_client_message(&bytes, &mut ledger, &mut video_sub, &mut audio_sub);
                    }
                    Some(Ok(ws::Message::Pong(payload))) => {
                        let ours = |(id, _): &mut (u64, Instant)| *payload == id.to_be_bytes();
                        if let Some((_, sent)) = ping_sent.take_if(ours) {
                            ledger.add_rtt_sample(Instant::now(), sent.elapsed());
                        }
                    }
                    Some(Ok(ws::Message::Close(_))) | None => return,
                    Some(Ok(_)) => {} // text/ping/pong: liveness only
                    Some(Err(_)) => return,
                }
            }
            _ = ping.tick() => {
                ping_id += 1;
                let payload = ping_id.to_be_bytes().to_vec();
                if out_tx.send(ws::Message::Ping(payload.into())).is_err() {
                    return; // writer gone
                }
                ping_sent = Some((ping_id, Instant::now()));
            }
            packet = video_recv(&mut video_sub) => match packet {
                Ok(packet) => {
                    let sub = video_sub.as_mut().expect("recv resolved, sub exists");
                    if route_video_packet(sub, packet, &mut ledger, &out_tx).is_err() {
                        return; // writer gone
                    }
                    sub.backpressure(&ledger, Instant::now());
                }
                // Skipped packets break the reference chain; resync on the
                // next IDR. Not a congestion signal by itself (the ledger
                // gates long before the 256-packet broadcast queue laps).
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    if let Some(sub) = video_sub.as_mut() {
                        warn!("realtime session lagged {n} video packets, requesting keyframe");
                        sub.handle.request_keyframe();
                        sub.gate = VideoGate::AwaitKeyframe { count_drops: false };
                    }
                }
                // Encoder shut down; a new subscribe opens a fresh stream.
                Err(broadcast::error::RecvError::Closed) => video_sub = None,
            },
            packet = audio_recv(&mut audio_sub) => match packet {
                Ok(packet) => {
                    if on_audio_packet(&packet, &mut ledger, &out_tx).is_err() {
                        return;
                    }
                }
                // Opus needs no resync; just skip ahead.
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    debug!("realtime session lagged {n} audio packets");
                }
                Err(broadcast::error::RecvError::Closed) => audio_sub = None,
            },
            _ = tick.tick() => {
                let now = Instant::now();
                if now.saturating_duration_since(last_heard) > SILENCE_TIMEOUT {
                    info!("realtime session closed: nothing from the client for {SILENCE_TIMEOUT:?}");
                    return;
                }
                if let Some(sub) = video_sub.as_mut() {
                    sub.backpressure(&ledger, now);
                    sub.bwe.feed(now);
                    let base = ledger.base_rtt();
                    sub.bwe.trace_line(now, base, ledger.inflight_bytes, sub.dropped, sub.backlogged);
                }
            }
        }
    }
}

/// Writer task: shovels encoded server messages onto the socket. Separate
/// from the session loop so a slow send never blocks ACK processing there.
async fn write_loop(
    mut sink: SplitSink<WebSocket, ws::Message>,
    mut out_rx: mpsc::UnboundedReceiver<ws::Message>,
) {
    while let Some(message) = out_rx.recv().await {
        if sink.send(message).await.is_err() {
            return; // session loop notices on its next send
        }
    }
    let _ = sink.close().await; // session ended; part politely
}

// ---- Client messages -------------------------------------------------------

/// Undecodable traffic is logged and dropped; only disconnects and
/// [`SILENCE_TIMEOUT`] end the session.
fn handle_client_message(
    bytes: &[u8],
    ledger: &mut AckLedger,
    video_sub: &mut Option<VideoSub>,
    audio_sub: &mut Option<audio::AudioHandle>,
) {
    let msg = match proto::RtClientMessage::decode(bytes) {
        Ok(proto::RtClientMessage { msg: Some(msg) }) => msg,
        Ok(proto::RtClientMessage { msg: None }) => return,
        Err(e) => {
            warn!("dropping undecodable realtime client message: {e}");
            return;
        }
    };
    match msg {
        rt_client_message::Msg::Subscribe(sub) => {
            // Only transitions act; a repeated `video: true` does not
            // re-read capability (see realtime.proto).
            if sub.video && video_sub.is_none() {
                let codecs: Vec<proto::VideoCodec> = sub
                    .video_codecs
                    .iter()
                    .filter_map(|&c| proto::VideoCodec::try_from(c).ok())
                    .collect();
                let requirements = video::StreamRequirements {
                    label: "websocket",
                    codecs,
                    supports_intra_refresh: sub.supports_intra_refresh,
                    keyframe_interval_secs: None,
                    supports_chroma444: sub.supports_chroma444,
                };
                match video::open_stream(requirements.clone()) {
                    Ok(handle) => {
                        // A joining client needs an IDR to start decoding
                        // mid-stream; frames are withheld until it lands.
                        handle.request_keyframe();
                        *video_sub = Some(VideoSub::new(handle, requirements));
                    }
                    // No error channel in the realtime protocol: the API
                    // session's video_input_state property is the place
                    // clients learn why video is unavailable.
                    Err(e) => warn!("realtime video subscribe failed: {e:#}"),
                }
            } else if !sub.video {
                *video_sub = None;
            }
            if sub.audio && audio_sub.is_none() {
                *audio_sub = Some(audio::open_stream());
            } else if !sub.audio {
                *audio_sub = None;
            }
        }
        rt_client_message::Msg::Ack(ack) => {
            let now = Instant::now();
            // The base from before this ack: an ack must not be its own
            // baseline (the first one, an IDR, would read zero service).
            let base = ledger.base_rtt();
            if let Some(info) = ledger.ack(ack.seq, now) {
                if let Some(sub) = video_sub {
                    sub.bwe.on_ack(now, info, base);
                    sub.bwe.feed(now);
                    sub.backpressure(ledger, now);
                }
            }
        }
        rt_client_message::Msg::RequestKeyframe(_) => {
            if let Some(sub) = video_sub {
                sub.handle.request_keyframe();
            }
        }
    }
}

// ---- Video path ------------------------------------------------------------

/// Per-frame congestion gate for the video subscription.
enum VideoGate {
    /// Withhold until the next IDR (subscribe, broadcast lag, or
    /// congestion exit — `count_drops` marks the last case, where the
    /// withheld frames still belong in `dropped`).
    AwaitKeyframe {
        count_drops: bool,
    },
    Streaming,
    /// Congested: withhold everything until the ledger clears.
    Dropping,
}

struct VideoSub {
    handle: video::StreamHandle,
    requirements: video::StreamRequirements,
    gate: VideoGate,
    dropped: u64,
    /// This connection holds the encoder input back ([`Self::backpressure`]).
    backlogged: bool,
    /// Last announced RtStreamInfo; re-sent (before the next frame) on any
    /// change.
    announced: Option<proto::RtStreamInfo>,
    bwe: WsBwe,
}

impl VideoSub {
    fn new(handle: video::StreamHandle, requirements: video::StreamRequirements) -> Self {
        VideoSub {
            handle,
            requirements,
            gate: VideoGate::AwaitKeyframe { count_drops: false },
            dropped: 0,
            backlogged: false,
            announced: None,
            bwe: WsBwe::new(),
        }
    }

    fn enter_dropping(&mut self, now: Instant) {
        // The gate is the last resort: the estimate must not stay above
        // the rate that just filled the window.
        self.bwe.on_gate(now);
        self.gate = VideoGate::Dropping;
    }

    fn backpressure(&mut self, ledger: &AckLedger, now: Instant) {
        let delay = ledger.backlog_delay(now);
        let on = delay > BACKLOG_DELAY && delay <= STALL_DELAY;
        if on != self.backlogged {
            trace!("realtime backpressure {on} (backlog {delay:?})");
            self.backlogged = on;
            self.handle.set_backlogged(on);
        }
    }
}

/// A packed carrier is one access unit and passes the congestion gate once.
fn route_video_packet(
    sub: &mut VideoSub,
    packet: Arc<video::EncodedPacket>,
    ledger: &mut AckLedger,
    out_tx: &mpsc::UnboundedSender<ws::Message>,
) -> Result<(), ()> {
    // An old-mode packet may still be in the broadcast queue after a join.
    if packet.view == video::View::Chroma444 && !sub.requirements.supports_chroma444 {
        return Ok(());
    }
    on_video_packet(sub, &packet, ledger, out_tx)
}

fn on_video_packet(
    sub: &mut VideoSub,
    packet: &video::EncodedPacket,
    ledger: &mut AckLedger,
    out_tx: &mpsc::UnboundedSender<ws::Message>,
) -> Result<(), ()> {
    let now = Instant::now();
    let stalled = ledger.backlog_delay(now) > STALL_DELAY;
    let keyframe = packet.keyframe;

    match sub.gate {
        VideoGate::Streaming => {
            if stalled {
                sub.enter_dropping(now);
                sub.dropped += 1;
                debug!(
                    "realtime video stalled: {} bytes in flight, backlog {:?}",
                    ledger.inflight_bytes,
                    ledger.backlog_delay(now)
                );
            } else {
                return send_video(sub, packet, ledger, out_tx, now);
            }
        }
        VideoGate::Dropping => {
            if ledger.backlog_delay(now) < BACKLOG_DELAY {
                if keyframe {
                    // Perfect resume point, no IDR round-trip needed.
                    sub.gate = VideoGate::Streaming;
                    return send_video(sub, packet, ledger, out_tx, now);
                }
                sub.handle.request_keyframe();
                sub.gate = VideoGate::AwaitKeyframe { count_drops: true };
                sub.dropped += 1;
            } else {
                sub.dropped += 1;
            }
        }
        VideoGate::AwaitKeyframe { count_drops } => {
            if stalled {
                sub.enter_dropping(now);
                sub.dropped += 1;
            } else if keyframe {
                sub.gate = VideoGate::Streaming;
                return send_video(sub, packet, ledger, out_tx, now);
            } else if count_drops {
                sub.dropped += 1;
            }
        }
    }
    Ok(())
}

fn send_video(
    sub: &mut VideoSub,
    packet: &video::EncodedPacket,
    ledger: &mut AckLedger,
    out_tx: &mpsc::UnboundedSender<ws::Message>,
    now: Instant,
) -> Result<(), ()> {
    let stream_info = proto::RtStreamInfo {
        codec: packet.codec as i32,
        fps_num: packet.fps.0 as u32,
        fps_den: packet.fps.1 as u32,
        chroma444: packet.view == video::View::Chroma444 && sub.requirements.supports_chroma444,
    };
    if sub.announced.as_ref() != Some(&stream_info) {
        // Tiny and rare: not worth a ledger entry, but ordered with the
        // frames by going through the same writer.
        let bytes = encode(rt_server_message::Msg::StreamInfo(stream_info));
        out_tx.send(binary(bytes)).map_err(|_| ())?;
        sub.announced = Some(stream_info);
    }

    let frame = proto::RtVideoFrame {
        seq: ledger.next_seq,
        capture_seq: packet.seq,
        ts_us: packet.ts_us,
        codec: packet.codec as i32,
        keyframe: packet.keyframe,
        dropped: sub.dropped,
        data: packet.data.clone(),
    };
    trace!(
        "realtime video seq={} capture_seq={} {} bytes",
        frame.seq,
        frame.capture_seq,
        frame.data.len()
    );
    let bytes = encode(rt_server_message::Msg::Video(frame));
    ledger.register(bytes.len(), now);
    out_tx.send(binary(bytes)).map_err(|_| ())
}

// ---- Audio path ------------------------------------------------------------

fn on_audio_packet(
    packet: &audio::AudioPacket,
    ledger: &mut AckLedger,
    out_tx: &mpsc::UnboundedSender<ws::Message>,
) -> Result<(), ()> {
    let now = Instant::now();
    if ledger.inflight_bytes > AUDIO_INFLIGHT_MAX || ledger.backlog_delay(now) > BACKLOG_DELAY {
        trace!(
            "realtime audio dropped: {} bytes in flight",
            ledger.inflight_bytes
        );
        return Ok(());
    }
    let frame = proto::RtAudioFrame {
        seq: ledger.next_seq,
        sample_index: packet.seq,
        data: packet.data.clone(),
    };
    let bytes = encode(rt_server_message::Msg::Audio(frame));
    ledger.register(bytes.len(), now);
    out_tx.send(binary(bytes)).map_err(|_| ())
}

// ---- ACK ledger ------------------------------------------------------------

/// Tracks every sent media message until the client's cumulative ack
/// covers it. The age of the oldest unacked message is the congestion
/// signal; ack round-trips feed a windowed-minimum base RTT so queueing
/// delay can be told apart from distance.
struct AckLedger {
    next_seq: u64,
    /// (seq, encoded bytes, enqueued at); push_back on send, drained from
    /// the front by acks.
    unacked: VecDeque<(u64, usize, Instant)>,
    inflight_bytes: usize,
    /// (taken at, ack RTT) samples inside [`RTT_WINDOW`].
    rtt_samples: VecDeque<(Instant, Duration)>,
}

impl AckLedger {
    fn new() -> Self {
        AckLedger {
            next_seq: 1,
            unacked: VecDeque::new(),
            inflight_bytes: 0,
            rtt_samples: VecDeque::new(),
        }
    }

    fn register(&mut self, bytes: usize, now: Instant) {
        self.unacked.push_back((self.next_seq, bytes, now));
        self.next_seq += 1;
        self.inflight_bytes += bytes;
    }

    /// Apply a cumulative ack: everything with seq <= `seq` is delivered.
    /// Returns what the ack newly covered (None for a stale/duplicate ack).
    fn ack(&mut self, seq: u64, now: Instant) -> Option<ws_bwe::AckInfo> {
        let mut covered: Option<(Instant, Instant)> = None; // (first, newest) sent
        let mut acked = 0;
        while let Some(&(s, bytes, at)) = self.unacked.front() {
            if s > seq {
                break;
            }
            self.unacked.pop_front();
            self.inflight_bytes -= bytes;
            acked += bytes;
            covered = Some((covered.map_or(at, |(first, _)| first), at));
        }
        let (first_sent, newest) = covered?;
        // The most recently sent of the covered messages gives the
        // tightest RTT bound this ack can support.
        let rtt = now.saturating_duration_since(newest);
        self.add_rtt_sample(now, rtt);
        Some(ws_bwe::AckInfo {
            bytes: acked,
            first_sent,
            rtt,
        })
    }

    fn add_rtt_sample(&mut self, now: Instant, rtt: Duration) {
        self.rtt_samples.push_back((now, rtt));
        while self
            .rtt_samples
            .front()
            .is_some_and(|&(t, _)| now.saturating_duration_since(t) > RTT_WINDOW)
        {
            self.rtt_samples.pop_front();
        }
    }

    /// Minimum ack RTT observed in the window; zero until the first ack
    /// (making early `backlog_delay` estimates conservative — pure age).
    fn base_rtt(&self) -> Duration {
        self.rtt_samples
            .iter()
            .map(|&(_, rtt)| rtt)
            .min()
            .unwrap_or(Duration::ZERO)
    }

    /// How long the oldest unacked message has queued: its age minus the
    /// base RTT. A keyframe's own drain counts: the frames that would wait
    /// behind it are exactly what backpressure skips.
    fn backlog_delay(&self, now: Instant) -> Duration {
        self.unacked.front().map_or(Duration::ZERO, |&(_, _, at)| {
            now.saturating_duration_since(at)
                .saturating_sub(self.base_rtt())
        })
    }
}

// ---- Small helpers ---------------------------------------------------------

fn encode(msg: rt_server_message::Msg) -> Vec<u8> {
    proto::RtServerMessage { msg: Some(msg) }.encode_to_vec()
}

fn binary(bytes: Vec<u8>) -> ws::Message {
    ws::Message::Binary(bytes.into())
}

async fn video_recv(
    sub: &mut Option<VideoSub>,
) -> Result<Arc<video::EncodedPacket>, broadcast::error::RecvError> {
    match sub {
        Some(s) => s.handle.recv().await,
        None => std::future::pending().await,
    }
}

async fn audio_recv(
    sub: &mut Option<audio::AudioHandle>,
) -> Result<Arc<audio::AudioPacket>, broadcast::error::RecvError> {
    match sub {
        Some(s) => s.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyframe_backlogs_the_queue_until_it_is_acked() {
        let t0 = Instant::now();
        let mut ledger = AckLedger::new();
        ledger.add_rtt_sample(t0, Duration::from_millis(1));
        // 230 KB IDR at 4 Mbit/s: 460 ms to drain, one frame behind it.
        ledger.register(230_000, t0);
        ledger.register(2_000, t0 + Duration::from_millis(17));
        let at = t0 + Duration::from_millis(470);
        assert!(ledger.backlog_delay(t0 + Duration::from_millis(50)) < BACKLOG_DELAY);
        assert!(ledger.backlog_delay(at) > BACKLOG_DELAY);
        // Acked: the frame that waited behind it counts until acked too.
        ledger.ack(1, at);
        assert!(ledger.backlog_delay(at + Duration::from_millis(10)) > BACKLOG_DELAY);
        ledger.ack(2, at + Duration::from_millis(10));
        assert_eq!(
            ledger.backlog_delay(at + Duration::from_millis(10)),
            Duration::ZERO
        );
    }
}
