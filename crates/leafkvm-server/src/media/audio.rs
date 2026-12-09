// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! HDMI audio capture -> 48 kHz stereo PCM fanout + Opus (WebRTC & Moonlight).
//!
//! Demand-driven like the video source: ALSA capture runs only while the
//! HDMI input reports audio present AND at least one [`AudioHandle`] or
//! [`PcmHandle`] is open.
//!
//! Internally captures in 5 ms periods (240 frames @ 48 kHz):
//! - When the HDMI audio source is already 48 kHz, samples take a zero-resample
//!   fast path directly to downstream consumers.
//! - [`PcmHandle`] consumers (e.g. Moonlight) receive 5 ms 48 kHz stereo `i16`
//!   chunks and run their own CBR LowDelay Opus encoder.
//! - [`AudioHandle`] consumers (WebRTC) receive 80 ms (16 x 5 ms) Opus packets
//!   encoded once and fanned out on a broadcast channel, preserving the exact
//!   existing wire format.

#[cfg(feature = "device")]
pub use real::*;
#[cfg(not(feature = "device"))]
pub use stub::*;

#[cfg(feature = "device")]
mod real {
    use std::ffi::CString;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock};
    use std::time::{Duration, Instant};

    use alsa::PollDescriptors as _;
    use color_eyre::eyre::{self, WrapErr as _};
    use rubato::Resampler as _;
    use tokio::io::unix::AsyncFd;
    use tokio::sync::{broadcast, Notify};
    use tokio_util::sync::CancellationToken;
    use tracing::{info, trace, warn};

    use crate::media::i2s_repair::SilenceEdgeRepair;
    use crate::media::video::bridge;

    /// Output sample rate shared by WebRTC and Moonlight.
    const SAMPLE_RATE_OUT: usize = 48_000;
    const CHANNELS: usize = 2;
    /// 5 ms @ 48 kHz = 240 stereo frames (480 i16 samples).
    const PCM_CHUNK_FRAMES: usize = SAMPLE_RATE_OUT / 200;
    /// 16 x 5 ms = 80 ms Opus packet for WebRTC.
    const WEBRTC_CHUNKS_PER_PACKET: usize = 16;
    const WEBRTC_PACKET_FRAMES: usize = PCM_CHUNK_FRAMES * WEBRTC_CHUNKS_PER_PACKET;
    const OPUS_BITRATE_KBPS: u32 = 64;

    /// One encoded Opus packet as fanned out to every open WebRTC handle.
    #[derive(Debug)]
    pub struct AudioPacket {
        pub data: Vec<u8>,
        /// Index of the packet's first sample on the 48 kHz output clock.
        pub seq: u64,
        /// Capture instant of the first sample.
        pub timestamp: Instant,
    }

    /// One 5 ms (240 frames) 48 kHz interleaved stereo S16LE PCM chunk.
    #[derive(Debug)]
    pub struct PcmFrame {
        pub samples: Vec<i16>,
        #[allow(dead_code)]
        pub timestamp: Instant,
    }

    struct Shared {
        packets: broadcast::Sender<Arc<AudioPacket>>,
        pcm_packets: broadcast::Sender<Arc<PcmFrame>>,
        clients: AtomicUsize,
        wake: Notify,
    }

    static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
        packets: broadcast::channel(32).0,
        // 64 * 5 ms = 320 ms buffer for low-latency PCM consumers.
        pcm_packets: broadcast::channel(64).0,
        clients: AtomicUsize::new(0),
        wake: Notify::new(),
    });

    /// A registered WebRTC Opus consumer.
    pub struct AudioHandle {
        rx: broadcast::Receiver<Arc<AudioPacket>>,
    }

    impl AudioHandle {
        pub async fn recv(&mut self) -> Result<Arc<AudioPacket>, broadcast::error::RecvError> {
            self.rx.recv().await
        }
    }

    impl Drop for AudioHandle {
        fn drop(&mut self) {
            if SHARED.clients.fetch_sub(1, Ordering::SeqCst) == 1 {
                SHARED.wake.notify_waiters();
            }
        }
    }

    /// A registered 5 ms 48 kHz stereo PCM consumer (e.g. Moonlight).
    pub struct PcmHandle {
        rx: broadcast::Receiver<Arc<PcmFrame>>,
    }

    impl PcmHandle {
        pub async fn recv(&mut self) -> Result<Arc<PcmFrame>, broadcast::error::RecvError> {
            self.rx.recv().await
        }
    }

    impl Drop for PcmHandle {
        fn drop(&mut self) {
            if SHARED.clients.fetch_sub(1, Ordering::SeqCst) == 1 {
                SHARED.wake.notify_waiters();
            }
        }
    }

    /// Register a WebRTC Opus consumer.
    pub fn open_stream() -> AudioHandle {
        if SHARED.clients.fetch_add(1, Ordering::SeqCst) == 0 {
            SHARED.wake.notify_waiters();
        }
        AudioHandle {
            rx: SHARED.packets.subscribe(),
        }
    }

    /// Register a 5 ms 48 kHz stereo PCM consumer.
    pub fn open_pcm_stream() -> PcmHandle {
        if SHARED.clients.fetch_add(1, Ordering::SeqCst) == 0 {
            SHARED.wake.notify_waiters();
        }
        PcmHandle {
            rx: SHARED.pcm_packets.subscribe(),
        }
    }

    /// Supervised task: watch the input's audio state and run the capture
    /// loop while there is audio and at least one consumer.
    pub async fn run(shutdown: CancellationToken) -> eyre::Result<()> {
        let mut bridge_rx = bridge::subscribe();
        let epoch = Instant::now();
        let next_seq = AtomicU64::new(0);
        let mut running: Option<u32> = None;
        let mut session = None;
        loop {
            let bridge::Audio {
                present,
                sample_rate: rate,
            } = bridge_rx.borrow_and_update().audio;
            let wanted =
                (present && rate > 0 && SHARED.clients.load(Ordering::SeqCst) > 0).then_some(rate);
            if wanted != running {
                session = None;
                running = wanted;
                if let Some(rate) = wanted {
                    info!("starting audio capture at {rate} Hz");
                    session = Some(Box::pin(capture(rate as usize, epoch, &next_seq)));
                } else {
                    info!("stopping audio capture");
                }
            }

            let res = tokio::select! {
                _ = shutdown.cancelled() => return Ok(()),
                res = async { session.as_mut().unwrap().await }, if session.is_some() => Some(res),
                r = bridge_rx.changed() => {
                    if r.is_err() {
                        return Ok(());
                    }
                    None
                }
                _ = SHARED.wake.notified() => None,
            };
            if let Some(res) = res {
                session = None;
                running = None;
                if let Err(e) = res {
                    warn!("audio capture failed: {e:#}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    async fn capture(sample_rate: usize, epoch: Instant, next_seq: &AtomicU64) -> eyre::Result<()> {
        // 5 ms ALSA period (240 frames @ 48 kHz, 220 frames @ 44.1 kHz).
        let period_size: usize = (sample_rate / 200).max(64);
        let direct_48k = sample_rate == SAMPLE_RATE_OUT;

        let pcm = alsa::PCM::open(
            &CString::new("hw:0,0").unwrap(),
            alsa::Direction::Capture,
            true,
        )
        .wrap_err("failed to open ALSA capture device hw:0,0")?;
        let actual_period_size = {
            let hwp = alsa::pcm::HwParams::any(&pcm)?;
            hwp.set_channels(CHANNELS as u32)?;
            hwp.set_rate(sample_rate as u32, alsa::ValueOr::Nearest)?;
            hwp.set_format(alsa::pcm::Format::s16())?;
            hwp.set_access(alsa::pcm::Access::RWInterleaved)?;
            hwp.set_period_size(period_size as _, alsa::ValueOr::Nearest)?;
            // 8 periods buffer (~40 ms) to absorb scheduling jitter without xruns.
            hwp.set_buffer_size((period_size * 8) as _)?;
            pcm.hw_params(&hwp)?;
            hwp.get_period_size()? as usize
        };
        pcm.start()?;

        if pcm.count() != 1 {
            return Err(eyre::eyre!(
                "expected exactly one ALSA poll descriptor, got {}",
                pcm.count()
            ));
        }
        let poll_fd: std::os::fd::RawFd = pcm.get()?[0].fd;
        let async_fd = AsyncFd::new(poll_fd)?;

        let period_samples = actual_period_size * CHANNELS;
        let mut alsa_buf: Vec<i16> = vec![0; period_samples];

        let mut resampler = if direct_48k {
            None
        } else {
            Some(rubato::FftFixedIn::<f32>::new(
                sample_rate,
                SAMPLE_RATE_OUT,
                actual_period_size,
                2,
                CHANNELS,
            )?)
        };
        let mut non_interleaved_in: Vec<Vec<f32>> = vec![vec![0.0; actual_period_size]; CHANNELS];
        let mut non_interleaved_out: Vec<Vec<f32>> = resampler
            .as_ref()
            .map(|r| r.output_buffer_allocate(true))
            .unwrap_or_default();

        let mut opus = opus::Encoder::new(
            SAMPLE_RATE_OUT as u32,
            opus::Channels::Stereo,
            opus::Application::Audio,
        )?;
        opus.set_bitrate(opus::Bitrate::Bits((OPUS_BITRATE_KBPS * 1000) as i32))?;
        opus.set_complexity(3)?;
        opus.set_vbr_constraint(true)?;
        opus.set_inband_fec(true)?;
        opus.set_packet_loss_perc(5)?;

        let mut repair = SilenceEdgeRepair::default();
        let mut pcm_accum: Vec<i16> = Vec::with_capacity(PCM_CHUNK_FRAMES * CHANNELS * 4);
        let mut webrtc_accum: Vec<i16> = Vec::with_capacity(WEBRTC_PACKET_FRAMES * CHANNELS);
        let mut webrtc_first_ts: Option<Instant> = None;
        let mut realign = true;

        loop {
            let mut guard = async_fd.readable().await?;
            guard.clear_ready();

            match pcm.io_i16()?.readi(&mut alsa_buf) {
                Ok(frames) => {
                    if frames == 0 {
                        continue;
                    }
                    let valid_samples = frames * CHANNELS;
                    let repaired = repair.process(&mut alsa_buf[..valid_samples], CHANNELS);
                    if repaired > 0 {
                        trace!("repaired {repaired} audio words after silence");
                    }

                    let total_frames_delay = pcm.delay().unwrap_or(0) as usize + frames;
                    let total_time_delay =
                        Duration::from_millis(((1000 * total_frames_delay) / sample_rate) as u64);
                    let timestamp = Instant::now() - total_time_delay;

                    if direct_48k {
                        pcm_accum.extend_from_slice(&alsa_buf[..valid_samples]);
                    } else if let Some(r) = resampler.as_mut() {
                        if frames != actual_period_size {
                            continue;
                        }
                        for (ch, out) in non_interleaved_in.iter_mut().enumerate() {
                            for (j, sample) in out.iter_mut().enumerate() {
                                *sample = alsa_buf[j * CHANNELS + ch] as f32 / i16::MAX as f32;
                            }
                        }
                        let (_in_cnt, out_cnt) = tokio::task::block_in_place(|| {
                            r.process_into_buffer(
                                &non_interleaved_in,
                                &mut non_interleaved_out,
                                None,
                            )
                        })?;
                        for i in 0..out_cnt {
                            for ch in 0..CHANNELS {
                                pcm_accum
                                    .push((non_interleaved_out[ch][i] * i16::MAX as f32) as i16);
                            }
                        }
                    }

                    let chunk_samples = PCM_CHUNK_FRAMES * CHANNELS;
                    while pcm_accum.len() >= chunk_samples {
                        let chunk: Vec<i16> = pcm_accum.drain(..chunk_samples).collect();

                        // 1. Fan out 5 ms PCM chunk to low-latency consumers (Moonlight).
                        if SHARED.pcm_packets.receiver_count() > 0 {
                            let _ = SHARED.pcm_packets.send(Arc::new(PcmFrame {
                                samples: chunk.clone(),
                                timestamp,
                            }));
                        }

                        // 2. Accumulate 80 ms Opus packet for WebRTC consumers.
                        if SHARED.packets.receiver_count() > 0 {
                            if webrtc_accum.is_empty() {
                                webrtc_first_ts = Some(timestamp);
                            }
                            webrtc_accum.extend_from_slice(&chunk);
                            if webrtc_accum.len() >= WEBRTC_PACKET_FRAMES * CHANNELS {
                                let data = tokio::task::block_in_place(|| {
                                    opus.encode_vec(
                                        &webrtc_accum[..WEBRTC_PACKET_FRAMES * CHANNELS],
                                        1100,
                                    )
                                })?;
                                let pkt_ts = webrtc_first_ts.take().unwrap_or(timestamp);
                                if realign {
                                    let wall = pkt_ts.saturating_duration_since(epoch).as_micros()
                                        * SAMPLE_RATE_OUT as u128
                                        / 1_000_000;
                                    next_seq.fetch_max(wall as u64, Ordering::Relaxed);
                                    realign = false;
                                }
                                let _ = SHARED.packets.send(Arc::new(AudioPacket {
                                    data,
                                    seq: next_seq
                                        .fetch_add(WEBRTC_PACKET_FRAMES as u64, Ordering::Relaxed),
                                    timestamp: pkt_ts,
                                }));
                                webrtc_accum.clear();
                            }
                        } else {
                            webrtc_accum.clear();
                            webrtc_first_ts = None;
                        }
                    }
                }
                Err(e) => match e.errno() {
                    libc::EAGAIN => {}
                    libc::EPIPE => {
                        warn!("audio xrun (overrun), recovering PCM in place");
                        pcm.recover(e.errno(), true)?;
                        pcm.start()?;
                        pcm_accum.clear();
                        webrtc_accum.clear();
                        webrtc_first_ts = None;
                        realign = true;
                    }
                    _ => return Err(e.into()),
                },
            }
        }
    }
}

#[cfg(not(feature = "device"))]
mod stub {
    use std::sync::Arc;
    use std::time::Instant;

    use tokio::sync::broadcast;

    #[allow(dead_code)]
    #[derive(Debug)]
    pub struct AudioPacket {
        pub data: Vec<u8>,
        pub seq: u64,
        pub timestamp: Instant,
    }

    #[allow(dead_code)]
    #[derive(Debug)]
    pub struct PcmFrame {
        pub samples: Vec<i16>,
        pub timestamp: Instant,
    }

    pub struct AudioHandle;

    #[allow(dead_code)]
    impl AudioHandle {
        pub async fn recv(&mut self) -> Result<Arc<AudioPacket>, broadcast::error::RecvError> {
            std::future::pending().await
        }
    }

    pub struct PcmHandle;

    #[allow(dead_code)]
    impl PcmHandle {
        pub async fn recv(&mut self) -> Result<Arc<PcmFrame>, broadcast::error::RecvError> {
            std::future::pending().await
        }
    }

    pub fn open_stream() -> AudioHandle {
        AudioHandle
    }

    #[allow(dead_code)]
    pub fn open_pcm_stream() -> PcmHandle {
        PcmHandle
    }
}
