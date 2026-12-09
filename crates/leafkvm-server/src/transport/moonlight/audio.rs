// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Moonlight audio RTP + AES-128-CBC + 4+2 FEC stream (UDP 48000).
//!
//! Consumes 5 ms 48 kHz stereo PCM chunks from [`crate::media::audio::open_pcm_stream`],
//! encodes with CBR `opus::Application::LowDelay`, optionally encrypts with
//! AES-128-CBC, and emits 2 OpenFEC parity packets after every 4 audio packets
//! using a millisecond RTP timestamp clock.

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{AudioStreamContext, SessionKeys};

#[cfg(feature = "device")]
pub(crate) async fn run_audio_stream(
    port: u16,
    ctx: AudioStreamContext,
    keys_rx: watch::Receiver<SessionKeys>,
    stop: CancellationToken,
) {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use fec_rs::ReedSolomon;
    use tokio::net::UdpSocket;
    use tracing::{info, trace, warn};

    use crate::media::audio;

    use super::crypto;

    const NR_DATA_SHARDS: usize = 4;
    const NR_PARITY_SHARDS: usize = 2;
    const NR_TOTAL_SHARDS: usize = NR_DATA_SHARDS + NR_PARITY_SHARDS;
    const RTP_HDR_SIZE: usize = 12;
    const FEC_HDR_SIZE: usize = 12;
    /// OpenFEC 2x4 parity matrix used by Moonlight audio queues.
    const AUDIO_PARITY_MATRIX: [u8; 8] = [0x77, 0x40, 0x38, 0x0e, 0xc7, 0xa7, 0x0d, 0x6c];

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    let socket = match UdpSocket::bind(addr).await {
        Ok(s) => s,
        Err(e) => {
            warn!("moonlight: failed to bind audio UDP port {port}: {e}");
            return;
        }
    };

    let packet_ms = match ctx.packet_duration_ms {
        10 => 10u32,
        _ => 5u32,
    };
    let chunks_per_pkt = (packet_ms / 5) as usize;
    let frame_samples = (48_000 / 1000) * packet_ms as usize * 2; // stereo i16

    let mut encoder =
        match opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::LowDelay) {
            Ok(e) => e,
            Err(e) => {
                warn!("moonlight: failed to create audio Opus encoder: {e}");
                return;
            }
        };
    let _ = encoder.set_vbr(false);
    let _ = encoder.set_bitrate(opus::Bitrate::Bits(96_000));

    let mut fec = match ReedSolomon::new(NR_DATA_SHARDS, NR_PARITY_SHARDS) {
        Ok(f) => f,
        Err(e) => {
            warn!("moonlight: failed to create audio FEC encoder: {e}");
            return;
        }
    };
    if let Err(e) = fec.set_parity_matrix(&AUDIO_PARITY_MATRIX) {
        warn!("moonlight: failed to set audio parity matrix: {e}");
        return;
    }

    let mut pcm_rx = audio::open_pcm_stream();
    let mut client_addr: Option<SocketAddr> = None;
    let mut ping_buf = [0u8; 256];
    let mut pcm_accum: Vec<i16> = Vec::with_capacity(frame_samples * 2);
    let mut opus_out = vec![0u8; 1024];

    let mut seq: u16 = 0;
    let mut ts_ms: u32 = 0;
    let mut base_seq: u16 = 0;
    let mut base_ts: u32 = 0;
    let mut block_shards: Vec<Vec<u8>> = vec![Vec::new(); NR_DATA_SHARDS];
    let mut block_pos: usize = 0;

    info!(
        "moonlight: audio stream started on UDP :{port} ({packet_ms}ms LowDelay CBR, encrypt={})",
        ctx.encrypt_audio
    );

    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            res = socket.recv_from(&mut ping_buf) => {
                if let Ok((len, peer)) = res {
                    if &ping_buf[..len] == b"PING" || len == 16 {
                        if client_addr != Some(peer) {
                            info!("moonlight: learned audio client UDP address {peer}");
                            client_addr = Some(peer);
                        } else {
                            trace!("moonlight: audio PING from {peer}");
                        }
                    }
                }
            }
            frame = pcm_rx.recv() => {
                let frame = match frame {
                    Ok(f) => f,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                let Some(peer) = client_addr else { continue };
                pcm_accum.extend_from_slice(&frame.samples);
                if pcm_accum.len() < frame_samples {
                    continue;
                }
                let encoded_len = match encoder.encode(&pcm_accum[..frame_samples], &mut opus_out) {
                    Ok(n) => n,
                    Err(e) => {
                        warn!("moonlight: audio Opus encode error: {e}");
                        pcm_accum.drain(..frame_samples);
                        continue;
                    }
                };
                pcm_accum.drain(..frame_samples);

                let payload = if ctx.encrypt_audio {
                    let keys = keys_rx.borrow();
                    let Ok(key) = <[u8; 16]>::try_from(keys.remote_input_key.as_slice()) else {
                        continue;
                    };
                    let iv_val = (keys.remote_input_key_id as u32).wrapping_add(seq as u32);
                    let mut iv = [0u8; 16];
                    iv[0..4].copy_from_slice(&iv_val.to_be_bytes());
                    match crypto::aes_cbc_encrypt(&opus_out[..encoded_len], &key, &iv) {
                        Ok(ct) => ct,
                        Err(e) => {
                            warn!("moonlight: audio AES-CBC encrypt failed: {e}");
                            continue;
                        }
                    }
                } else {
                    opus_out[..encoded_len].to_vec()
                };

                if block_pos == 0 {
                    base_seq = seq;
                    base_ts = ts_ms;
                }

                let mut pkt = Vec::with_capacity(RTP_HDR_SIZE + payload.len());
                pkt.push(0x80);
                pkt.push(97);
                pkt.extend_from_slice(&seq.to_be_bytes());
                pkt.extend_from_slice(&ts_ms.to_be_bytes());
                pkt.extend_from_slice(&0u32.to_be_bytes());
                pkt.extend_from_slice(&payload);

                let _ = socket.send_to(&pkt, peer).await;

                block_shards[block_pos] = pkt;
                block_pos += 1;
                seq = seq.wrapping_add(1);
                ts_ms = ts_ms.wrapping_add(packet_ms);

                if block_pos == NR_DATA_SHARDS {
                    // Pad all 4 data shards to max length in this block for RS 4+2.
                    let max_len = block_shards.iter().map(|s| s.len()).max().unwrap_or(RTP_HDR_SIZE);
                    let payload_len = max_len.saturating_sub(RTP_HDR_SIZE);
                    let mut rs_bufs: Vec<Vec<u8>> = Vec::with_capacity(NR_TOTAL_SHARDS);
                    for d in &mut block_shards {
                        d.resize(max_len, 0);
                        rs_bufs.push(std::mem::take(d));
                    }
                    for _ in 0..NR_PARITY_SHARDS {
                        rs_bufs.push(vec![0u8; max_len]);
                    }
                    let mut slices: Vec<&mut [u8]> =
                        rs_bufs.iter_mut().map(|v| v.as_mut_slice()).collect();
                    if fec.encode(&mut slices).is_ok() {
                        for p in 0..NR_PARITY_SHARDS {
                            let parity_bytes = &rs_bufs[NR_DATA_SHARDS + p][RTP_HDR_SIZE..];
                            let mut fec_pkt = Vec::with_capacity(RTP_HDR_SIZE + FEC_HDR_SIZE + payload_len);
                            // RTP header (pt = 127)
                            fec_pkt.push(0x80);
                            fec_pkt.push(127);
                            fec_pkt.extend_from_slice(&seq.wrapping_add(p as u16).to_be_bytes());
                            fec_pkt.extend_from_slice(&0u32.to_be_bytes());
                            fec_pkt.extend_from_slice(&0u32.to_be_bytes());
                            // AudioFecHeader
                            fec_pkt.push(p as u8);
                            fec_pkt.push(97);
                            fec_pkt.extend_from_slice(&base_seq.to_be_bytes());
                            fec_pkt.extend_from_slice(&base_ts.to_be_bytes());
                            fec_pkt.extend_from_slice(&0u32.to_be_bytes());
                            // Parity payload
                            fec_pkt.extend_from_slice(parity_bytes);
                            let _ = socket.send_to(&fec_pkt, peer).await;
                        }
                    }
                    block_pos = 0;
                    let _ = chunks_per_pkt;
                }
            }
        }
    }

    info!("moonlight: audio stream stopped");
}

#[cfg(not(feature = "device"))]
pub(crate) async fn run_audio_stream(
    _port: u16,
    _ctx: AudioStreamContext,
    _keys_rx: watch::Receiver<SessionKeys>,
    stop: CancellationToken,
) {
    stop.cancelled().await;
}
