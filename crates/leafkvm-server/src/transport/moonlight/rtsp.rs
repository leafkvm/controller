// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Moonlight RTSP handshake server (TCP 48010).
//!
//! Handles `OPTIONS`, `DESCRIBE`, `SETUP`, `ANNOUNCE`, and `PLAY`, populating
//! the negotiated video/audio contexts in [`SessionManager`] and starting the
//! streaming tasks on `PLAY`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::time::Duration;

use rtsp_types::headers::{self, Transport};
use rtsp_types::Method;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

use super::{AudioStreamContext, MoonlightConfig, SessionManager, VideoFormat, VideoStreamContext};

const MAX_RTSP_REQUEST_BYTES: usize = 64 * 1024;
const RTSP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[repr(u8)]
enum EncryptionFlags {
    ControlV2 = 0x01,
    Video = 0x02,
    Audio = 0x04,
}

pub(crate) async fn run(
    config: MoonlightConfig,
    sessions: SessionManager,
    shutdown: CancellationToken,
) -> color_eyre::eyre::Result<()> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), config.rtsp_port);
    let listener = TcpListener::bind(addr).await?;
    info!("moonlight: RTSP listening on {addr}");

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            res = listener.accept() => {
                let (stream, peer) = match res {
                    Ok(v) => v,
                    Err(e) => {
                        warn!("moonlight: RTSP accept error: {e}");
                        continue;
                    }
                };
                let cfg = config.clone();
                let sm = sessions.clone();
                tokio::spawn(async move {
                    handle_connection(stream, peer, cfg, sm).await;
                });
            }
        }
    }
    Ok(())
}

fn sdp_description(config: &MoonlightConfig) -> String {
    let mut enc_flags = EncryptionFlags::ControlV2 as u8 | EncryptionFlags::Audio as u8;
    if config.encrypt_video {
        enc_flags |= EncryptionFlags::Video as u8;
    }
    let mut s = String::new();
    s.push_str("a=x-ss-general.featureFlags:0\n");
    s.push_str(&format!("a=x-ss-general.encryptionSupported:{enc_flags}\n"));
    s.push_str("sprop-parameter-sets=AAAAAU\n");
    s.push_str("a=x-nv-video[0].refPicInvalidation:0\n");
    s.push_str("a=fmtp:96 packetization-mode=1\n");
    // Stereo Opus config: 2 channels, 1 stream, 1 coupled stream, mapping [0, 1]
    s.push_str("a=fmtp:97 surround-params=21101\n");
    s
}

fn rtsp_response(
    cseq: i32,
    version: rtsp_types::Version,
    status: rtsp_types::StatusCode,
) -> rtsp_types::Response<Vec<u8>> {
    rtsp_types::Response::builder(version, status)
        .header(headers::CSEQ, cseq.to_string())
        .build(Vec::new())
}

fn get_sdp_attr<T: FromStr>(sdp: &sdp_types::Session, name: &str) -> Result<T, ()> {
    let attr = sdp
        .get_first_attribute_value(name)
        .map_err(|_| ())?
        .ok_or(())?;
    attr.trim().parse::<T>().map_err(|_| ())
}

fn replace_bytes(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut rest = haystack;
    while let Some(pos) = rest.windows(from.len()).position(|w| w == from) {
        out.extend_from_slice(&rest[..pos]);
        out.extend_from_slice(to);
        rest = &rest[pos + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}

async fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    config: MoonlightConfig,
    sessions: SessionManager,
) {
    if !sessions.has_active_session().await {
        warn!("moonlight: rejected RTSP connection from {peer}: no active session");
        return;
    }

    let mut message_buf = Vec::new();
    let deadline = tokio::time::Instant::now() + RTSP_REQUEST_TIMEOUT;
    let mut chunk = [0u8; 2048];

    let message = loop {
        let n = match tokio::time::timeout_at(deadline, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => return,
            Ok(Ok(n)) => n,
            Ok(Err(e)) => {
                warn!("moonlight: RTSP read error from {peer}: {e}");
                return;
            }
            Err(_) => {
                warn!("moonlight: RTSP read timeout from {peer}");
                return;
            }
        };
        if message_buf.len() + n > MAX_RTSP_REQUEST_BYTES {
            warn!("moonlight: RTSP request from {peer} exceeded max size");
            return;
        }
        message_buf.extend_from_slice(&chunk[..n]);

        // Moonlight sends non-standard `SETUP streamid=...` and `PLAY /` request URIs.
        let normalized = replace_bytes(&message_buf, b"streamid", b"rtsp://localhost?streamid");
        let normalized = replace_bytes(&normalized, b"PLAY /", b"PLAY rtsp://localhost/");
        match rtsp_types::Message::parse(&normalized) {
            Ok((msg, _consumed)) => break msg,
            Err(rtsp_types::ParseError::Incomplete(_)) => continue,
            Err(e) => {
                warn!("moonlight: RTSP parse error from {peer}: {e:?}");
                return;
            }
        }
    };

    let rtsp_types::Message::Request(request) = message else {
        return;
    };

    let cseq: i32 = request
        .header(&headers::CSEQ)
        .and_then(|v| v.as_str().parse().ok())
        .unwrap_or(0);

    debug!(
        "moonlight: RTSP {:?} {:?} (CSeq={cseq}) from {peer}",
        request.method(),
        request.request_uri()
    );

    let response = match request.method() {
        Method::Options => {
            rtsp_types::Response::builder(request.version(), rtsp_types::StatusCode::Ok)
                .header(headers::CSEQ, cseq.to_string())
                .header(headers::PUBLIC, "OPTIONS DESCRIBE SETUP ANNOUNCE PLAY")
                .build(Vec::new())
        }

        Method::Describe => {
            let desc = sdp_description(&config);
            trace!("moonlight: RTSP DESCRIBE SDP:\n{desc}");
            rtsp_types::Response::builder(request.version(), rtsp_types::StatusCode::Ok)
                .header(headers::CSEQ, cseq.to_string())
                .build(desc.into_bytes())
        }

        Method::Setup => handle_setup(&request, cseq, &config),

        Method::Announce => handle_announce(&request, cseq, &config, &sessions).await,

        Method::Play => {
            if let Err(e) = sessions.start_streaming().await {
                warn!("moonlight: failed to start streaming on PLAY: {e}");
                rtsp_response(
                    cseq,
                    request.version(),
                    rtsp_types::StatusCode::InternalServerError,
                )
            } else {
                rtsp_types::Response::builder(request.version(), rtsp_types::StatusCode::Ok)
                    .header(headers::CSEQ, cseq.to_string())
                    .build(Vec::new())
            }
        }

        other => {
            warn!("moonlight: unsupported RTSP method {other:?}");
            rtsp_response(
                cseq,
                request.version(),
                rtsp_types::StatusCode::MethodNotAllowed,
            )
        }
    };

    let mut out = Vec::new();
    if let Err(e) = response.write(&mut out) {
        warn!("moonlight: RTSP serialize error: {e}");
        return;
    }
    if let Err(e) = stream.write_all(&out).await {
        warn!("moonlight: RTSP write error to {peer}: {e}");
    }
}

fn handle_setup(
    request: &rtsp_types::Request<Vec<u8>>,
    cseq: i32,
    config: &MoonlightConfig,
) -> rtsp_types::Response<Vec<u8>> {
    let Ok(Some(transports)) = request.typed_header::<rtsp_types::headers::Transports>() else {
        return rtsp_response(cseq, request.version(), rtsp_types::StatusCode::BadRequest);
    };
    let Some(Transport::Other(_)) = (*transports).first() else {
        return rtsp_response(cseq, request.version(), rtsp_types::StatusCode::BadRequest);
    };
    let Some(uri) = request.request_uri() else {
        return rtsp_response(cseq, request.version(), rtsp_types::StatusCode::BadRequest);
    };
    let Some((k, v)) = uri.query_pairs().next() else {
        return rtsp_response(cseq, request.version(), rtsp_types::StatusCode::BadRequest);
    };
    if k != "streamid" {
        return rtsp_response(cseq, request.version(), rtsp_types::StatusCode::BadRequest);
    }

    let port = match v.split('/').next() {
        Some("video") => config.video_port,
        Some("audio") => config.audio_port,
        Some("control") => config.control_port,
        _ => return rtsp_response(cseq, request.version(), rtsp_types::StatusCode::BadRequest),
    };

    debug!("moonlight: RTSP SETUP streamid={v} -> server_port={port}");
    rtsp_types::Response::builder(request.version(), rtsp_types::StatusCode::Ok)
        .header(headers::CSEQ, cseq.to_string())
        .header(headers::SESSION, "LeafKVMSession;timeout = 90".to_string())
        .header(headers::TRANSPORT, format!("server_port={port}"))
        .build(Vec::new())
}

async fn handle_announce(
    request: &rtsp_types::Request<Vec<u8>>,
    cseq: i32,
    config: &MoonlightConfig,
    sessions: &SessionManager,
) -> rtsp_types::Response<Vec<u8>> {
    debug!(
        "moonlight: RTSP ANNOUNCE SDP:\n{}",
        String::from_utf8_lossy(request.body())
    );
    let sdp = match sdp_types::Session::parse(request.body()) {
        Ok(s) => s,
        Err(e) => {
            warn!("moonlight: failed to parse ANNOUNCE SDP: {e}");
            return rtsp_response(cseq, request.version(), rtsp_types::StatusCode::BadRequest);
        }
    };

    let width: u32 = get_sdp_attr(&sdp, "x-nv-video[0].clientViewportWd").unwrap_or(1920);
    let height: u32 = get_sdp_attr(&sdp, "x-nv-video[0].clientViewportHt").unwrap_or(1080);
    let fps: u32 = get_sdp_attr(&sdp, "x-nv-video[0].maxFPS")
        .unwrap_or(60)
        .max(1);
    let packet_size: usize = get_sdp_attr(&sdp, "x-nv-video[0].packetSize")
        .unwrap_or(1392)
        .clamp(200, 1450);
    let bitrate_kbps: usize = get_sdp_attr(&sdp, "x-ml-video.configuredBitrateKbps")
        .or_else(|_| get_sdp_attr(&sdp, "x-nv-vqos[0].bw.maximumBitrateKbps"))
        .unwrap_or(20_000);
    let minimum_fec_packets: u32 =
        get_sdp_attr(&sdp, "x-nv-vqos[0].fec.minRequiredFecPackets").unwrap_or(2);
    let bitstream_format: u32 = get_sdp_attr(&sdp, "x-nv-vqos[0].bitStreamFormat").unwrap_or(0);
    let video_format = match bitstream_format {
        1 => VideoFormat::Hevc,
        _ => VideoFormat::H264,
    };
    let client_enc_flags: u8 = get_sdp_attr(&sdp, "x-ss-general.encryptionEnabled").unwrap_or(0);
    let packet_duration_ms: u32 = get_sdp_attr(&sdp, "x-nv-aqos.packetDuration").unwrap_or(5);

    let video_ctx = VideoStreamContext {
        width,
        height,
        fps,
        packet_size,
        bitrate_bps: bitrate_kbps.saturating_mul(1000),
        minimum_fec_packets,
        video_format,
        encrypt_video: config.encrypt_video
            && (client_enc_flags & EncryptionFlags::Video as u8 != 0),
    };

    let audio_ctx = AudioStreamContext {
        packet_duration_ms,
        encrypt_audio: client_enc_flags & EncryptionFlags::Audio as u8 != 0,
    };

    info!(
        "moonlight: RTSP ANNOUNCE negotiated {:?} {}x{}@{}fps {} kbps pkt={}B audio={}ms enc_flags=0x{:02x}",
        video_ctx.video_format,
        video_ctx.width,
        video_ctx.height,
        video_ctx.fps,
        bitrate_kbps,
        video_ctx.packet_size,
        audio_ctx.packet_duration_ms,
        client_enc_flags
    );

    sessions.set_stream_contexts(video_ctx, audio_ctx).await;

    rtsp_types::Response::builder(request.version(), rtsp_types::StatusCode::Ok)
        .header(headers::CSEQ, cseq.to_string())
        .build(Vec::new())
}
