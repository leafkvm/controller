//! Control & Connection Manager (CM) IPC for RustDesk.
//!
//! Speaks RustDesk's native length-prefixed JSON IPC protocol over UNIX domain
//! sockets without pulling in `hbb_common` or `parity-tokio-ipc`:
//! - Main IPC client (`/tmp/RustDesk/ipc`): queries `id`, `OnlineStatus`, and
//!   `VideoConnCount` to serve the lazy `RustdeskStatus` property.
//! - CM IPC server (`/tmp/RustDesk/ipc_cm`): receives `Login` / `Close` /
//!   `Disconnected` from RustDesk's connection server, broadcasts
//!   `proto::RustdeskCmEvent` to the GUI/WebUI, and forwards
//!   `proto::RustdeskCmActionRequest` (`Authorize` / `Close`) back.

use std::collections::HashMap;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use color_eyre::eyre;
use leafkvm_common::proto;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::properties::Bus;

const MAIN_IPC_PATH: &str = "/tmp/RustDesk/ipc";
const CM_IPC_PATH: &str = "/tmp/RustDesk/ipc_cm";
const MAX_IPC_FRAME_LEN: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Wire framing: exact match for hbb_common::bytes_codec::BytesCodec
// ---------------------------------------------------------------------------

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    let len = payload.len();
    if len <= 0x3F {
        writer.write_all(&[(len << 2) as u8]).await?;
    } else if len <= 0x3FFF {
        let h = ((len << 2) as u16) | 0x1;
        writer.write_all(&h.to_le_bytes()).await?;
    } else if len <= 0x3F_FFFF {
        let h = ((len << 2) as u32) | 0x2;
        writer
            .write_all(&[(h & 0xFF) as u8, ((h >> 8) & 0xFF) as u8, ((h >> 16) & 0xFF) as u8])
            .await?;
    } else if len <= 0x3FFF_FFFF {
        let h = ((len << 2) as u32) | 0x3;
        writer.write_all(&h.to_le_bytes()).await?;
    } else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "IPC frame too large"));
    }
    writer.write_all(payload).await?;
    writer.flush().await
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Vec<u8>> {
    let mut first = [0u8; 1];
    reader.read_exact(&mut first).await?;
    let head_len = ((first[0] & 0x3) + 1) as usize;
    let mut n = first[0] as usize;
    if head_len > 1 {
        let mut rest = [0u8; 3];
        reader.read_exact(&mut rest[..head_len - 1]).await?;
        for (i, &b) in rest[..head_len - 1].iter().enumerate() {
            n |= (b as usize) << ((i + 1) * 8);
        }
    }
    n >>= 2;
    if n > MAX_IPC_FRAME_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "IPC frame exceeds limit"));
    }
    let mut buf = vec![0u8; n];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn send_json<W: AsyncWrite + Unpin, T: Serialize>(writer: &mut W, val: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(val)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_frame(writer, &bytes).await
}

async fn recv_json<R: AsyncRead + Unpin, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> io::Result<T> {
    let bytes = read_frame(reader).await?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

// ---------------------------------------------------------------------------
// Main IPC client (/tmp/RustDesk/ipc)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", content = "c")]
enum MainData {
    OnlineStatus(Option<(i64, bool)>),
    Config((String, Option<String>)),
    VideoConnCount(Option<usize>),
    #[serde(other)]
    Other,
}

async fn main_ipc_request(stream: &mut UnixStream, req: &MainData) -> io::Result<MainData> {
    send_json(stream, req).await?;
    timeout(Duration::from_millis(500), recv_json(stream))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "main ipc read timeout"))?
}

/// Query RustDesk's main IPC for `proto::RustdeskStatus`.
///
/// Mirrors the status code convention expected by `leafkvm-gui`:
/// - `-2`: RustDesk daemon unreachable / not running
/// - `-1`: rendezvous failed
/// - `0`: connecting
/// - `> 0`: online latency in ms
pub async fn query_status() -> proto::RustdeskStatus {
    let Ok(Ok(mut stream)) =
        timeout(Duration::from_millis(300), UnixStream::connect(MAIN_IPC_PATH)).await
    else {
        return proto::RustdeskStatus {
            latency_ms: -2,
            self_id: 0,
            key_registered: false,
            conn_count: 0,
        };
    };

    let self_id = match main_ipc_request(&mut stream, &MainData::Config(("id".into(), None))).await
    {
        Ok(MainData::Config((k, Some(v)))) if k == "id" => v.parse::<i64>().unwrap_or(0),
        _ => 0,
    };

    let (latency_ms, key_registered) =
        match main_ipc_request(&mut stream, &MainData::OnlineStatus(None)).await {
            Ok(MainData::OnlineStatus(Some((lat, reg)))) => (lat as i32, reg),
            _ => (-1, false),
        };

    let conn_count = match main_ipc_request(&mut stream, &MainData::VideoConnCount(None)).await {
        Ok(MainData::VideoConnCount(Some(n))) => n as u32,
        _ => 0,
    };

    proto::RustdeskStatus {
        latency_ms,
        self_id,
        key_registered,
        conn_count,
    }
}

// ---------------------------------------------------------------------------
// CM IPC server (/tmp/RustDesk/ipc_cm)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", content = "c")]
enum CmData {
    Login {
        id: i32,
        peer_id: String,
        name: String,
        authorized: bool,
    },
    Close,
    Disconnected,
    Authorize,
    #[serde(other)]
    Unknown,
}

static CM_CONNS: LazyLock<Mutex<HashMap<i32, mpsc::UnboundedSender<CmData>>>> =
    LazyLock::new(Default::default);

pub fn cm_action(conn_id: i32, approve: bool) -> eyre::Result<()> {
    let tx = CM_CONNS
        .lock()
        .unwrap()
        .get(&conn_id)
        .cloned()
        .ok_or_else(|| eyre::eyre!("no active RustDesk CM connection with id {conn_id}"))?;
    let cmd = if approve {
        CmData::Authorize
    } else {
        CmData::Close
    };
    tx.send(cmd)
        .map_err(|_| eyre::eyre!("RustDesk CM connection task closed"))
}

async fn handle_cm_conn(mut stream: UnixStream, bus: Bus, shutdown: CancellationToken) {
    let (tx, mut rx) = mpsc::unbounded_channel::<CmData>();
    let mut conn_id: Option<i32> = None;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            res = recv_json::<_, CmData>(&mut stream) => {
                match res {
                    Ok(CmData::Login { id, peer_id, name, authorized }) => {
                        conn_id = Some(id);
                        CM_CONNS.lock().unwrap().insert(id, tx.clone());
                        info!(conn_id = id, %peer_id, %name, authorized, "rustdesk cm: login request");
                        bus.event(proto::Event {
                            event: Some(proto::event::Event::RustdeskCmEvent(
                                proto::RustdeskCmEvent {
                                    event: Some(proto::rustdesk_cm_event::Event::LoginRequest(
                                        proto::rustdesk_cm_event::LoginRequest {
                                            conn_id: id,
                                            peer_id,
                                            name,
                                            authorized,
                                        },
                                    )),
                                },
                            )),
                        });
                    }
                    Ok(CmData::Close | CmData::Disconnected) => {
                        debug!(?conn_id, "rustdesk cm: peer closed");
                        break;
                    }
                    Ok(CmData::Unknown | CmData::Authorize) => {}
                    Err(e) => {
                        debug!(?conn_id, "rustdesk cm: stream ended: {e}");
                        break;
                    }
                }
            }
            Some(cmd) = rx.recv() => {
                let is_auth = matches!(cmd, CmData::Authorize);
                if let Err(e) = send_json(&mut stream, &cmd).await {
                    warn!(?conn_id, "rustdesk cm: failed to send command: {e}");
                    break;
                }
                if is_auth {
                    info!(?conn_id, "rustdesk cm: authorized");
                }
            }
        }
    }

    if let Some(id) = conn_id {
        CM_CONNS.lock().unwrap().remove(&id);
        bus.event(proto::Event {
            event: Some(proto::event::Event::RustdeskCmEvent(
                proto::RustdeskCmEvent {
                    event: Some(proto::rustdesk_cm_event::Event::ConnectionClosed(
                        proto::rustdesk_cm_event::ConnectionClosed { conn_id: id },
                    )),
                },
            )),
        });
    }
}

/// Run the RustDesk CM IPC server on `/tmp/RustDesk/ipc_cm`.
pub async fn run_cm(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let path = Path::new(CM_IPC_PATH);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o777));
    }
    let _ = std::fs::remove_file(path);

    let listener = UnixListener::bind(path)?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o777));
    info!("rustdesk cm: IPC server listening at {}", path.display());

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            res = listener.accept() => {
                match res {
                    Ok((stream, _)) => {
                        let b = bus.clone();
                        let s = shutdown.clone();
                        tokio::spawn(async move {
                            handle_cm_conn(stream, b, s).await;
                        });
                    }
                    Err(e) => {
                        warn!("rustdesk cm: accept error: {e}");
                    }
                }
            }
        }
    }

    let _ = std::fs::remove_file(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bytes_codec_roundtrip_across_length_tiers() {
        for len in [0usize, 1, 0x3F, 0x40, 0x3FFF, 0x4000] {
            let payload = vec![0xABu8; len];
            let mut wire = Vec::new();
            write_frame(&mut wire, &payload).await.unwrap();
            let mut cursor = wire.as_slice();
            let decoded = read_frame(&mut cursor).await.unwrap();
            assert_eq!(decoded, payload);
        }
    }
}
