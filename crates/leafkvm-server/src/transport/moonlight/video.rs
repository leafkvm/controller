// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Moonlight video RTP + Multi-FEC packetizer and UDP 47998 streaming loop.
//!
//! Consumes encoded Annex-B H.264 / H.265 packets directly from
//! [`crate::media::video::open_stream`] (VEPU511 progressive encoder) and
//! packetizes them into `NV_VIDEO_PACKET` shards protected by our pure-Rust
//! AArch64 NEON Reed-Solomon encoder ([`super::fec::FastReedSolomon`]).

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use leafkvm_common::proto;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

use crate::media::{auto_bitrate, video};

use super::crypto;
use super::fec::FastReedSolomon;
use super::{SessionKeys, VideoFormat, VideoStreamContext};

const MAX_SHARDS: usize = 255;
const NV_VIDEO_PACKET_SIZE: usize = 16;
const RTP_HEADER_SIZE: usize = 12;
const PADDING_SIZE: usize = 4;
const NV_PACKET_OFFSET: usize = RTP_HEADER_SIZE + PADDING_SIZE;
const PAYLOAD_OFFSET: usize = NV_PACKET_OFFSET + NV_VIDEO_PACKET_SIZE;
/// Per-shard AES-128-GCM encryption prefix: iv(12) + frameNumber(4) + tag(16).
const ENC_PREFIX_SIZE: usize = 12 + 4 + 16;
const MAX_FEC_BLOCKS: usize = 4;
const MAX_DATA_SHARDS_PER_BLOCK: usize = 1023;
const VIDEO_FRAME_HEADER_SIZE: usize = 8;

#[repr(u8)]
enum RtpFlag {
    ContainsPicData = 0x1,
    EndOfFrame = 0x2,
    StartOfFrame = 0x4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum FrameType {
    Predicted = 1,
    Key = 2,
}

fn fec_parameters(data_shards: usize, percentage: u8, minimum: u32) -> (usize, usize) {
    let max_parity = MAX_SHARDS.saturating_sub(data_shards);
    let minimum = (minimum as usize).min(max_parity);
    let minimum_percentage = if minimum == 0 {
        0
    } else {
        (minimum - 1) * 100 / data_shards + 1
    };
    let max_percentage = (max_parity * 100 / data_shards).min(u8::MAX as usize);
    let percentage = (percentage as usize)
        .max(minimum_percentage)
        .min(max_percentage);
    ((data_shards * percentage).div_ceil(100), percentage)
}

fn write_rtp_header(buf: &mut [u8], sequence_number: u16, timestamp: u32) {
    buf[0] = 0x90;
    buf[1] = 0;
    buf[2..4].copy_from_slice(&sequence_number.to_be_bytes());
    buf[4..8].copy_from_slice(&timestamp.to_be_bytes());
    buf[8..12].copy_from_slice(&0u32.to_be_bytes());
}

fn write_nv_video_packet(
    buf: &mut [u8],
    stream_packet_index: u32,
    frame_index: u32,
    flags: u8,
    multi_fec_blocks: u8,
    fec_info: u32,
) {
    buf[0..4].copy_from_slice(&stream_packet_index.to_le_bytes());
    buf[4..8].copy_from_slice(&frame_index.to_le_bytes());
    buf[8] = flags;
    buf[9] = 0;
    buf[10] = 0x10;
    buf[11] = multi_fec_blocks;
    buf[12..16].copy_from_slice(&fec_info.to_le_bytes());
}

fn copy_header_and_data(
    dst: &mut [u8],
    header: &[u8; VIDEO_FRAME_HEADER_SIZE],
    encoded_data: &[u8],
    offset: usize,
    len: usize,
) {
    let total = VIDEO_FRAME_HEADER_SIZE + encoded_data.len();
    let end = (offset + len).min(total);
    let mut written = 0;

    if offset < VIDEO_FRAME_HEADER_SIZE {
        let header_end = VIDEO_FRAME_HEADER_SIZE.min(end);
        let n = header_end - offset;
        dst[written..written + n].copy_from_slice(&header[offset..header_end]);
        written += n;
        if end > VIDEO_FRAME_HEADER_SIZE {
            let n = end - VIDEO_FRAME_HEADER_SIZE;
            dst[written..written + n].copy_from_slice(&encoded_data[..n]);
        }
    } else {
        let data_start = offset - VIDEO_FRAME_HEADER_SIZE;
        let data_end = end - VIDEO_FRAME_HEADER_SIZE;
        let n = data_end - data_start;
        dst[written..written + n].copy_from_slice(&encoded_data[data_start..data_end]);
    }
}

pub(crate) struct ShardBatch {
    data: Vec<u8>,
    shard_size: usize,
}

impl ShardBatch {
    fn empty() -> Self {
        Self {
            data: Vec::new(),
            shard_size: 0,
        }
    }

    fn extend(&mut self, other: ShardBatch) {
        if self.shard_size == 0 {
            *self = other;
            return;
        }
        debug_assert_eq!(self.shard_size, other.shard_size);
        self.data.extend_from_slice(&other.data);
    }

    fn shards(&self) -> impl Iterator<Item = &[u8]> {
        let size = self.shard_size.max(1);
        self.data.chunks_exact(size)
    }
}

struct ShardBuf {
    data: Vec<u8>,
    stride: usize,
    prefix_size: usize,
    data_size: usize,
    shard_count: usize,
}

impl ShardBuf {
    fn new(shard_count: usize, data_size: usize, prefix_size: usize) -> Self {
        let stride = prefix_size + data_size;
        Self {
            data: vec![0u8; shard_count * stride],
            stride,
            prefix_size,
            data_size,
            shard_count,
        }
    }

    fn shard_mut(&mut self, index: usize) -> &mut [u8] {
        let start = index * self.stride + self.prefix_size;
        &mut self.data[start..start + self.data_size]
    }

    fn prefix_mut(&mut self, index: usize) -> &mut [u8] {
        let start = index * self.stride;
        &mut self.data[start..start + self.prefix_size]
    }

    fn as_fec_slices(&mut self) -> Vec<&mut [u8]> {
        let ptr = self.data.as_mut_ptr();
        let stride = self.stride;
        let prefix_size = self.prefix_size;
        let data_size = self.data_size;
        (0..self.shard_count)
            .map(|i| unsafe {
                std::slice::from_raw_parts_mut(ptr.add(i * stride + prefix_size), data_size)
            })
            .collect()
    }

    fn into_batch(self) -> ShardBatch {
        ShardBatch {
            data: self.data,
            shard_size: self.stride,
        }
    }
}

pub(crate) struct Packetizer {
    fec_encoders: HashMap<(usize, usize), FastReedSolomon>,
    encrypt: bool,
    gcm_key: Option<[u8; 16]>,
    last_key_id: i64,
    gcm_iv_counter: u64,
}

impl Packetizer {
    pub(crate) fn new(encrypt: bool) -> Self {
        Self {
            fec_encoders: HashMap::new(),
            encrypt,
            gcm_key: None,
            last_key_id: i64::MIN,
            gcm_iv_counter: 0,
        }
    }

    fn update_key(&mut self, keys: &SessionKeys) {
        if !self.encrypt || keys.remote_input_key_id == self.last_key_id {
            return;
        }
        self.last_key_id = keys.remote_input_key_id;
        if let Ok(key) = <[u8; 16]>::try_from(keys.remote_input_key.as_slice()) {
            self.gcm_key = Some(key);
            self.gcm_iv_counter = 0;
        } else {
            warn!(
                "moonlight: video key len {} != 16",
                keys.remote_input_key.len()
            );
            self.gcm_key = None;
        }
    }

    fn get_fec_encoder(
        &mut self,
        nr_data_shards: usize,
        nr_parity_shards: usize,
    ) -> Result<&FastReedSolomon, String> {
        Ok(
            match self.fec_encoders.entry((nr_data_shards, nr_parity_shards)) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => {
                    e.insert(FastReedSolomon::new(nr_data_shards, nr_parity_shards)?)
                }
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn packetize(
        &mut self,
        encoded_data: &[u8],
        frame_type: FrameType,
        requested_packet_size: usize,
        minimum_fec_packets: u32,
        fec_percentage: u8,
        frame_number: u32,
        sequence_number: &mut u32,
        rtp_timestamp: u32,
        keys: &SessionKeys,
    ) -> Result<ShardBatch, String> {
        self.update_key(keys);

        let requested_shard_payload_size = requested_packet_size - NV_VIDEO_PACKET_SIZE;
        let packet_data_len = VIDEO_FRAME_HEADER_SIZE + encoded_data.len();
        let last_shard_size = match packet_data_len % requested_shard_payload_size {
            0 => requested_shard_payload_size,
            rem => rem,
        };

        let mut header_bytes = [0u8; VIDEO_FRAME_HEADER_SIZE];
        header_bytes[0] = 0x01;
        header_bytes[1..3].copy_from_slice(&0u16.to_le_bytes());
        header_bytes[3] = frame_type as u8;
        header_bytes[4..8].copy_from_slice(&(last_shard_size as u32).to_le_bytes());

        let requested_shard_size = PAYLOAD_OFFSET + requested_shard_payload_size;
        let prefix_size = if self.gcm_key.is_some() {
            ENC_PREFIX_SIZE
        } else {
            0
        };

        let nr_data_shards = packet_data_len.div_ceil(requested_shard_payload_size);
        if nr_data_shards == 0 || nr_data_shards > MAX_FEC_BLOCKS * MAX_DATA_SHARDS_PER_BLOCK {
            return Err(format!(
                "frame {frame_number} shard count {nr_data_shards} out of bounds"
            ));
        }

        let data_shards_per_block = MAX_SHARDS * 100 / (100 + fec_percentage as usize);
        let nr_blocks = nr_data_shards
            .div_ceil(data_shards_per_block)
            .min(MAX_FEC_BLOCKS);
        let (shards_per_block, larger_blocks) =
            (nr_data_shards / nr_blocks, nr_data_shards % nr_blocks);
        let last_block_index = (nr_blocks as u8 - 1) << 6;

        let mut all_shards = ShardBatch::empty();

        for block_index in 0..nr_blocks {
            let start = block_index * shards_per_block + block_index.min(larger_blocks);
            let end = start + shards_per_block + usize::from(block_index < larger_blocks);
            let nr_data = end - start;
            let (nr_parity, wire_fec_pct) =
                fec_parameters(nr_data, fec_percentage, minimum_fec_packets);

            let total_shards = nr_data + nr_parity;
            let mut shard_buf = ShardBuf::new(total_shards, requested_shard_size, prefix_size);

            for (block_shard_idx, data_shard_idx) in (start..end).enumerate() {
                let payload_start = data_shard_idx * requested_shard_payload_size;
                let payload_len = requested_shard_payload_size.min(packet_data_len - payload_start);
                let shard = shard_buf.shard_mut(block_shard_idx);

                write_rtp_header(shard, *sequence_number as u16, rtp_timestamp);

                let mut flags = RtpFlag::ContainsPicData as u8;
                if block_shard_idx == 0 {
                    flags |= RtpFlag::StartOfFrame as u8;
                }
                if block_shard_idx == nr_data - 1 {
                    flags |= RtpFlag::EndOfFrame as u8;
                }
                write_nv_video_packet(
                    &mut shard[NV_PACKET_OFFSET..NV_PACKET_OFFSET + NV_VIDEO_PACKET_SIZE],
                    *sequence_number << 8,
                    frame_number,
                    flags,
                    ((block_index as u8) << 4) | last_block_index,
                    (block_shard_idx << 12 | nr_data << 22 | wire_fec_pct << 4) as u32,
                );

                copy_header_and_data(
                    &mut shard[PAYLOAD_OFFSET..],
                    &header_bytes,
                    encoded_data,
                    payload_start,
                    payload_len,
                );
                *sequence_number = sequence_number.wrapping_add(1);
            }

            if nr_parity > 0 {
                let encoder = self.get_fec_encoder(nr_data, nr_parity)?;
                let mut fec_slices = shard_buf.as_fec_slices();
                encoder.encode(&mut fec_slices);

                for p in 0..nr_parity {
                    let shard = shard_buf.shard_mut(nr_data + p);
                    shard[0] = 0x90;
                    shard[1] = 0;
                    shard[2..4].copy_from_slice(&(*sequence_number as u16).to_be_bytes());

                    let nv = &mut shard[NV_PACKET_OFFSET..NV_PACKET_OFFSET + NV_VIDEO_PACKET_SIZE];
                    nv[4..8].copy_from_slice(&frame_number.to_le_bytes());
                    nv[11] = ((block_index as u8) << 4) | last_block_index;
                    let fec_info = ((nr_data + p) << 12 | nr_data << 22 | wire_fec_pct << 4) as u32;
                    nv[12..16].copy_from_slice(&fec_info.to_le_bytes());

                    *sequence_number = sequence_number.wrapping_add(1);
                }
            }

            if let Some(key) = self.gcm_key {
                for shard_idx in 0..total_shards {
                    let mut iv = [0u8; 12];
                    iv[..8].copy_from_slice(&self.gcm_iv_counter.to_le_bytes());
                    iv[11] = b'V';
                    self.gcm_iv_counter += 1;

                    let shard_data = shard_buf.shard_mut(shard_idx);
                    let tag = crypto::aes_gcm_encrypt_in_place_detached(&key, &iv, shard_data)?;

                    let prefix = shard_buf.prefix_mut(shard_idx);
                    prefix[..12].copy_from_slice(&iv);
                    prefix[12..16].copy_from_slice(&frame_number.to_le_bytes());
                    prefix[16..32].copy_from_slice(&tag);
                }
            }

            all_shards.extend(shard_buf.into_batch());
        }

        Ok(all_shards)
    }
}

fn mono_us() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as i64 * 1_000_000 + ts.tv_nsec as i64 / 1_000
}

fn bind_video_udp(port: u16) -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    let _ = sock.set_send_buffer_size(2 * 1024 * 1024);
    let _ = sock.set_tos_v4(160);
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port).into())?;
    UdpSocket::from_std(sock.into())
}

/// Runs one active Moonlight video streaming session until `stop` is cancelled.
pub(crate) async fn run_video_stream(
    port: u16,
    fec_percentage: u8,
    ctx: VideoStreamContext,
    keys_rx: watch::Receiver<SessionKeys>,
    mut idr_rx: broadcast::Receiver<()>,
    stop: CancellationToken,
) {
    let socket = match bind_video_udp(port) {
        Ok(s) => s,
        Err(e) => {
            warn!("moonlight: failed to bind video UDP port {port}: {e}");
            return;
        }
    };

    let codec = match ctx.video_format {
        VideoFormat::H264 => proto::VideoCodec::H264,
        VideoFormat::Hevc => proto::VideoCodec::H265,
    };

    let mut stream = match video::open_stream(video::StreamRequirements {
        label: "moonlight",
        codecs: vec![codec],
        supports_intra_refresh: false,
        keyframe_interval_secs: None,
        supports_chroma444: false,
    }) {
        Ok(h) => h,
        Err(e) => {
            warn!("moonlight: failed to open video stream: {e:#}");
            return;
        }
    };

    // Feed the RTSP negotiated bitrate into auto_bitrate so BestExperience
    // does not fall back to the 1000 kbps unmeasured guess.
    let abr_source = auto_bitrate::SourceId::new();
    let feed_bps = ((ctx.bitrate_bps as f64) / 0.8).min(u32::MAX as f64) as u32;
    let feed_sample = move || {
        auto_bitrate::record_sample(
            abr_source,
            auto_bitrate::Sample {
                estimate_bps: feed_bps,
                acked_bps: Some(ctx.bitrate_bps.min(u32::MAX as usize) as u32),
                overuse: false,
                alr: false,
                loss_limited: false,
            },
        );
    };
    feed_sample();
    let mut abr_tick = tokio::time::interval(Duration::from_secs(1));

    info!(
        "moonlight: video stream started on UDP :{port} ({:?}, {}x{}@{}fps, {} kbps, pkt={}B, fec={}%)",
        ctx.video_format,
        ctx.width,
        ctx.height,
        ctx.fps,
        ctx.bitrate_bps / 1000,
        ctx.packet_size,
        fec_percentage
    );

    let mut packetizer = Packetizer::new(ctx.encrypt_video);
    let mut client_addr: Option<SocketAddr> = None;
    let mut frame_number: u32 = 0;
    let mut sequence_number: u32 = 0;
    let mut first_ts_us: Option<i64> = None;
    let mut need_keyframe = true;
    let mut ping_buf = [0u8; 256];
    let mut last_log = Instant::now();
    let mut frames_sent: u64 = 0;
    let mut win_frames: u64 = 0;
    let mut sum_cap_enc_us: u64 = 0;
    let mut sum_pkt_us: u64 = 0;
    let mut sum_send_us: u64 = 0;
    let mut max_total_us: u64 = 0;

    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = abr_tick.tick() => {
                feed_sample();
            }
            Ok(()) = idr_rx.recv() => {
                debug!("moonlight: IDR requested via control channel");
                need_keyframe = true;
                stream.request_keyframe();
            }
            res = socket.recv_from(&mut ping_buf) => {
                if let Ok((len, addr)) = res {
                    if &ping_buf[..len] == b"PING" || len == 16 {
                        if client_addr != Some(addr) {
                            info!("moonlight: learned video client UDP address {addr} (ping len={len})");
                            client_addr = Some(addr);
                            need_keyframe = true;
                            stream.request_keyframe();
                        } else {
                            trace!("moonlight: video PING from {addr}");
                        }
                    }
                }
            }
            pkt = stream.recv() => {
                match pkt {
                    Ok(pkt) => {
                        let Some(addr) = client_addr else { continue };
                        if pkt.codec != codec || pkt.view != video::View::Single {
                            continue;
                        }
                        if need_keyframe {
                            if !pkt.keyframe {
                                continue;
                            }
                            need_keyframe = false;
                        }

                        frame_number = frame_number.wrapping_add(1);
                        if frame_number == 0 {
                            frame_number = 1;
                        }
                        let base_ts = *first_ts_us.get_or_insert(pkt.ts_us);
                        let delta_us = pkt.ts_us.saturating_sub(base_ts).max(0) as u64;
                        let rtp_ts = ((delta_us * 90) / 1000) as u32;
                        let frame_type = if pkt.keyframe {
                            FrameType::Key
                        } else {
                            FrameType::Predicted
                        };
                        let t_recv_mono = mono_us();
                        let cap_enc_us = t_recv_mono.saturating_sub(pkt.ts_us).max(0) as u64;
                        let t_pkt = Instant::now();
                        let keys = keys_rx.borrow().clone();

                        match packetizer.packetize(
                            &pkt.data,
                            frame_type,
                            ctx.packet_size,
                            ctx.minimum_fec_packets,
                            fec_percentage,
                            frame_number,
                            &mut sequence_number,
                            rtp_ts,
                            &keys,
                        ) {
                            Ok(batch) => {
                                let pkt_us = t_pkt.elapsed().as_micros() as u64;
                                let t_send = Instant::now();
                                for shard in batch.shards() {
                                    if let Err(e) = socket.send_to(shard, addr).await {
                                        warn!("moonlight: video UDP send error: {e}");
                                        break;
                                    }
                                }
                                let send_us = t_send.elapsed().as_micros() as u64;
                                frames_sent += 1;
                                win_frames += 1;
                                sum_cap_enc_us += cap_enc_us;
                                sum_pkt_us += pkt_us;
                                sum_send_us += send_us;
                                max_total_us = max_total_us.max(cap_enc_us + pkt_us + send_us);
                                if pkt.keyframe {
                                    info!(
                                        "moonlight: sent IDR frame #{frame_number} ({} B, {} shards, cap+enc={:.2}ms pkt={:.2}ms send={:.2}ms) to {addr}",
                                        pkt.data.len(),
                                        batch.data.len() / batch.shard_size.max(1),
                                        cap_enc_us as f64 / 1000.0,
                                        pkt_us as f64 / 1000.0,
                                        send_us as f64 / 1000.0,
                                    );
                                }
                                if last_log.elapsed() >= Duration::from_secs(5) && win_frames > 0 {
                                    info!(
                                        "moonlight: host latency avg (n={win_frames}): cap+enc={:.2}ms, packetize+FEC={:.2}ms, udp_send={:.2}ms, max_total={:.2}ms",
                                        (sum_cap_enc_us as f64 / win_frames as f64) / 1000.0,
                                        (sum_pkt_us as f64 / win_frames as f64) / 1000.0,
                                        (sum_send_us as f64 / win_frames as f64) / 1000.0,
                                        max_total_us as f64 / 1000.0,
                                    );
                                    win_frames = 0;
                                    sum_cap_enc_us = 0;
                                    sum_pkt_us = 0;
                                    sum_send_us = 0;
                                    max_total_us = 0;
                                    last_log = Instant::now();
                                }
                            }
                            Err(e) => {
                                warn!("moonlight: packetize failed: {e}");
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!("moonlight: video consumer lagged by {n} frames, requesting keyframe");
                        need_keyframe = true;
                        stream.request_keyframe();
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }

    auto_bitrate::forget(abr_source);
    info!("moonlight: video stream stopped (sent {frames_sent} frames)");
}
