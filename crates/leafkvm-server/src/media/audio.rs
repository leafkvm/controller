// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! HDMI audio capture -> Opus.
//!
//! Same seam pattern as [`crate::media::video`]: real implementation behind the
//! `device` cargo feature (the feature covers the whole hardware media
//! pipeline), inert stubs without, so the WebRTC transport never needs its
//! own cfg.
//!
//! Demand-driven like the video source: ALSA capture runs only while the
//! HDMI input reports audio present AND at least one [`AudioHandle`] is
//! open (a WebRTC connection with an audio m-line). Packets fan out on a
//! broadcast channel; a handle that lags simply skips ahead — Opus decodes
//! on from the next packet, unlike video there is no reference chain to
//! resync.
//!
//! The wire format is fixed at 48 kHz stereo Opus (WebRTC's native audio
//! clock); the capture rate follows the source and is resampled. The
//! protocol has no audio settings yet, so bitrate is a constant here.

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

    /// Everything is resampled to WebRTC's native Opus clock.
    const SAMPLE_RATE_OUT: usize = 48_000;
    const CHANNELS: usize = 2;
    /// TODO: make configurable once the protocol grows audio settings; a
    /// higher rate needs more CPU than the encode currently budgets.
    const OPUS_BITRATE_KBPS: u32 = 64;

    /// One encoded Opus packet as fanned out to every open handle.
    #[derive(Debug)]
    pub struct AudioPacket {
        pub data: Vec<u8>,
        /// Index of the packet's first sample on the 48 kHz output clock —
        /// the RTP timestamp downstream. Monotonic for the process lifetime
        /// and kept in step with wall-clock time across capture gaps.
        pub seq: u64,
        /// Capture instant of the first sample (ALSA read time minus the
        /// device+buffer delay).
        pub timestamp: Instant,
    }

    struct Shared {
        packets: broadcast::Sender<Arc<AudioPacket>>,
        clients: AtomicUsize,
        /// Wakes [`run`] on 0<->1 client transitions.
        wake: Notify,
    }

    static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
        // ~32 packets = 2.5 s of audio; a receiver that far behind lost
        // interactivity anyway and just skips ahead on Lagged.
        packets: broadcast::channel(32).0,
        clients: AtomicUsize::new(0),
        wake: Notify::new(),
    });

    /// A registered audio consumer. Dropping it unregisters; capture stops
    /// when the last handle goes.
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

    /// Register an audio consumer, starting capture if it is the first one
    /// (and the input has audio).
    pub fn open_stream() -> AudioHandle {
        if SHARED.clients.fetch_add(1, Ordering::SeqCst) == 0 {
            SHARED.wake.notify_waiters();
        }
        AudioHandle {
            rx: SHARED.packets.subscribe(),
        }
    }

    /// Supervised task: watch the input's audio state and run the capture
    /// loop while there is audio and at least one consumer.
    pub async fn run(shutdown: CancellationToken) -> eyre::Result<()> {
        let mut bridge_rx = bridge::subscribe();
        // Shared output timeline across capture sessions; see [`capture`].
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
            // Only a change restarts capture: the bridge's report also changes
            // with video and receiver status.
            if wanted != running {
                session = wanted.map(|rate| {
                    info!("audio input ready (sample rate = {rate}), starting capture");
                    Box::pin(capture(rate as usize, epoch, &next_seq))
                });
                running = wanted;
            }
            let capture = async {
                match session.as_mut() {
                    Some(session) => session.await,
                    None => std::future::pending().await,
                }
            };
            let res = tokio::select! {
                _ = shutdown.cancelled() => return Ok(()),
                res = capture => Some(res),
                changed = bridge_rx.changed() => {
                    changed?;
                    None
                }
                _ = SHARED.wake.notified() => None,
            };
            if let Some(res) = res {
                session = None;
                running = None;
                if let Err(e) = res {
                    warn!("audio capture failed: {e:#}");
                    // Back off so a persistent fault (device busy,
                    // xrun storm) doesn't melt into a hot loop.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    /// One capture session at the source's `sample_rate`: ALSA S16LE
    /// interleaved stereo -> non-interleaved f32 -> rubato resample to
    /// 48 kHz -> Opus. Runs until an error; dropped by [`run`]
    /// when consumers or the audio source go away.
    ///
    /// Nothing is sent while there is no audio. To make such gaps look like
    /// gaps (not like a sudden latency jump that bloats the receiver's jitter
    /// buffer), the first packet after a (re)start is placed at its capture
    /// time on the `epoch`-based 48 kHz clock, never before `next_seq`;
    /// packets within a session are contiguous.
    async fn capture(sample_rate: usize, epoch: Instant, next_seq: &AtomicU64) -> eyre::Result<()> {
        // 40 ms ALSA periods, encoded two at a time = 80 ms Opus packets.
        let period_size: usize = sample_rate / 25;
        let m = 2;

        let pcm = alsa::PCM::open(
            &CString::new("hw:0,0").unwrap(),
            alsa::Direction::Capture,
            true,
        )
        .wrap_err("failed to open ALSA capture device hw:0,0")?;
        {
            let hwp = alsa::pcm::HwParams::any(&pcm)?;
            hwp.set_channels(CHANNELS as u32)?;
            hwp.set_rate(sample_rate as u32, alsa::ValueOr::Nearest)?;
            hwp.set_format(alsa::pcm::Format::s16())?;
            hwp.set_access(alsa::pcm::Access::RWInterleaved)?;
            hwp.set_period_size(period_size as _, alsa::ValueOr::Nearest)?;
            pcm.hw_params(&hwp)?;
        }
        pcm.start()?;

        if pcm.count() != 1 {
            return Err(eyre::eyre!(
                "expected exactly one ALSA poll descriptor, got {}",
                pcm.count()
            ));
        }
        let poll_fd: std::os::fd::RawFd = pcm.get()?[0].fd;
        let async_fd = AsyncFd::new(poll_fd)?;

        let period_samples = period_size * CHANNELS;
        let mut buf: Vec<i16> = vec![0; period_samples * m];
        let mut buf_pos = 0;

        let mut non_interleaved_input: Vec<Vec<f32>> = vec![vec![0.; period_size * m]; CHANNELS];
        let period_size_out = period_size * SAMPLE_RATE_OUT / sample_rate;
        let mut non_interleaved_output: Vec<Vec<f32>> =
            vec![vec![0.; period_size_out * m]; CHANNELS];
        let mut interleaved_output: Vec<i16> = vec![0; period_size_out * CHANNELS * m];

        let mut resampler = rubato::FftFixedInOut::<f32>::new(
            sample_rate,
            SAMPLE_RATE_OUT,
            period_size * m,
            CHANNELS,
        )?;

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

        let mut realign = true;
        loop {
            let mut guard = async_fd.readable().await?;
            // ALSA's poll fd rarely reports EWOULDBLOCK on short reads, so clear
            // readiness unconditionally and re-poll.
            guard.clear_ready();

            match pcm
                .io_i16()?
                .readi(&mut buf[buf_pos..buf_pos + period_samples])
            {
                Ok(frames) => {
                    if frames * CHANNELS != period_samples {
                        warn!("short audio read: got {frames} frames at buf_pos={buf_pos}");
                    }
                    buf_pos += frames * CHANNELS;
                    if buf_pos < buf.len() {
                        continue;
                    }

                    let repaired = repair.process(&mut buf, CHANNELS);
                    if repaired > 0 {
                        trace!("repaired {repaired} audio words after silence");
                    }

                    let total_frames_delay = pcm.delay()? as usize + buf.len() / CHANNELS;
                    let total_time_delay =
                        Duration::from_millis(((1000 * total_frames_delay) / sample_rate) as u64);
                    let timestamp = Instant::now() - total_time_delay;

                    let frames = buf.len() / CHANNELS;
                    for (ch, out) in non_interleaved_input.iter_mut().enumerate() {
                        for (j, sample) in out.iter_mut().take(frames).enumerate() {
                            *sample = buf[j * CHANNELS + ch] as f32 / i16::MAX as f32;
                        }
                    }

                    let (in_cnt, out_cnt) = tokio::task::block_in_place(|| {
                        resampler.process_into_buffer(
                            &non_interleaved_input,
                            &mut non_interleaved_output,
                            None,
                        )
                    })?;
                    trace!("resampled {in_cnt} frames into {out_cnt} frames");

                    for i in 0..period_size_out * m {
                        for ch in 0..CHANNELS {
                            interleaved_output[i * CHANNELS + ch] =
                                (non_interleaved_output[ch][i] * i16::MAX as f32) as i16;
                        }
                    }

                    let data =
                        tokio::task::block_in_place(|| opus.encode_vec(&interleaved_output, 1100))?;
                    trace!(
                        "encoded {} audio samples into {} bytes",
                        buf_pos,
                        data.len()
                    );

                    if realign {
                        let wall = timestamp.saturating_duration_since(epoch).as_micros()
                            * SAMPLE_RATE_OUT as u128
                            / 1_000_000;
                        next_seq.fetch_max(wall as u64, Ordering::Relaxed);
                        realign = false;
                    }

                    let _ = SHARED.packets.send(Arc::new(AudioPacket {
                        data,
                        seq: next_seq.fetch_add((period_size_out * m) as u64, Ordering::Relaxed),
                        timestamp,
                    }));
                    buf_pos = 0;
                }
                Err(e) => match e.errno() {
                    // EWOULDBLOCK/EAGAIN — spurious readable wakeup.
                    libc::EAGAIN => {}
                    // EPIPE (ALSA overrun): recover in place to avoid a heavy
                    // PCM/resampler/Opus rebuild loop under load.
                    libc::EPIPE => {
                        warn!("audio xrun (overrun), recovering PCM in place");
                        pcm.recover(e.errno(), true)?;
                        pcm.start()?;
                        buf_pos = 0; // drop the partially-filled period
                        realign = true; // the overrun dropped audio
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

    /// Never yields a packet; audio m-lines are answered but silent.
    pub struct AudioHandle;

    #[allow(dead_code)]
    impl AudioHandle {
        pub async fn recv(&mut self) -> Result<Arc<AudioPacket>, broadcast::error::RecvError> {
            std::future::pending().await
        }
    }

    pub fn open_stream() -> AudioHandle {
        AudioHandle
    }
}
