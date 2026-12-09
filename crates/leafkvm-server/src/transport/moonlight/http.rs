// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Moonlight HTTP (TCP 47989) and HTTPS mTLS (TCP 47984) control & pairing APIs.
//!
//! Uses `axum` + `openssl` (`tokio-openssl` + `hyper`), reusing the existing
//! OpenSSL stack in `leafkvm-server` without introducing a second TLS stack.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::SystemTime;

use axum::body::Body;
use axum::extract::{Extension, Query, State};
use axum::http::{header, Request, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use color_eyre::eyre;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use openssl::pkey::PKey;
use openssl::ssl::{Ssl, SslAcceptor, SslMethod, SslVerifyMode};
use openssl::x509::X509;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_openssl::SslStream;
use tokio_util::sync::CancellationToken;
use tower::Service as _;
use tracing::{debug, info, warn};

use super::clients::{ClientManager, PendingClient};
use super::crypto;
use super::{MoonlightConfig, SessionKeys, SessionManager};

const SERVERINFO_APP_VERSION: &str = "7.1.431.-1";
const SERVERINFO_GFE_VERSION: &str = "3.23.0.74";
/// H.264 4:2:0 (0x03) | HEVC 4:2:0 (0x100) = 259.
const SERVER_CODEC_MODE_SUPPORT: u32 = 0x0000_0103;

/// Minimal valid 1x1 dark-green PNG for `/appasset`.
const BOXART_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0x10, 0x60, 0x18, 0x00,
    0x00, 0x00, 0x9E, 0x00, 0x2F, 0xD8, 0x9C, 0x5A, 0x33, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

#[derive(Clone)]
struct ConnMeta {
    local_addr: SocketAddr,
    is_https: bool,
    peer_cert_fp: Option<String>,
}

#[derive(Clone)]
struct AppState {
    config: MoonlightConfig,
    hostname: String,
    unique_id: String,
    clients: ClientManager,
    sessions: SessionManager,
    shutdown: CancellationToken,
}

pub(crate) async fn run_http(
    config: MoonlightConfig,
    hostname: String,
    unique_id: String,
    clients: ClientManager,
    sessions: SessionManager,
    shutdown: CancellationToken,
) -> eyre::Result<()> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), config.http_port);
    let listener = TcpListener::bind(addr).await?;
    info!("moonlight: HTTP listening on {addr}");

    let state = AppState {
        config,
        hostname,
        unique_id,
        clients,
        sessions,
        shutdown: shutdown.clone(),
    };
    let router = build_router(state);

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            res = listener.accept() => {
                let (stream, _peer) = match res {
                    Ok(v) => v,
                    Err(e) => {
                        warn!("moonlight: HTTP accept error: {e}");
                        continue;
                    }
                };
                let local_addr = stream.local_addr().unwrap_or(addr);
                let router = router.clone();
                let meta = ConnMeta {
                    local_addr,
                    is_https: false,
                    peer_cert_fp: None,
                };
                tokio::spawn(async move {
                    serve_http1(TokioIo::new(stream), router, meta).await;
                });
            }
        }
    }
    Ok(())
}

pub(crate) async fn run_https(
    config: MoonlightConfig,
    hostname: String,
    unique_id: String,
    cert_pem: &str,
    key_pem: &str,
    clients: ClientManager,
    sessions: SessionManager,
    shutdown: CancellationToken,
) -> eyre::Result<()> {
    let acceptor = build_mtls_acceptor(cert_pem, key_pem)?;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), config.https_port);
    let listener = TcpListener::bind(addr).await?;
    info!("moonlight: HTTPS (mTLS) listening on {addr}");

    let state = AppState {
        config,
        hostname,
        unique_id,
        clients,
        sessions,
        shutdown: shutdown.clone(),
    };
    let router = build_router(state);

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            res = listener.accept() => {
                let (stream, peer) = match res {
                    Ok(v) => v,
                    Err(e) => {
                        warn!("moonlight: HTTPS accept error: {e}");
                        continue;
                    }
                };
                let local_addr = stream.local_addr().unwrap_or(addr);
                let acceptor = acceptor.clone();
                let router = router.clone();
                tokio::spawn(async move {
                    let ssl = match Ssl::new(acceptor.context()) {
                        Ok(s) => s,
                        Err(e) => {
                            warn!("moonlight: SSL init error for {peer}: {e}");
                            return;
                        }
                    };
                    let mut tls = match SslStream::new(ssl, stream) {
                        Ok(s) => s,
                        Err(e) => {
                            warn!("moonlight: SslStream error for {peer}: {e}");
                            return;
                        }
                    };
                    if let Err(e) = Pin::new(&mut tls).accept().await {
                        debug!("moonlight: TLS handshake failed from {peer}: {e}");
                        return;
                    }
                    let peer_cert_fp = tls
                        .ssl()
                        .peer_certificate()
                        .and_then(|c| crypto::x509_fingerprint(&c).ok());
                    let meta = ConnMeta {
                        local_addr,
                        is_https: true,
                        peer_cert_fp,
                    };
                    serve_http1(TokioIo::new(tls), router, meta).await;
                });
            }
        }
    }
    Ok(())
}

fn build_mtls_acceptor(cert_pem: &str, key_pem: &str) -> eyre::Result<Arc<SslAcceptor>> {
    let cert = X509::from_pem(cert_pem.as_bytes())?;
    let key = PKey::private_key_from_pem(key_pem.as_bytes())?;
    let mut builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server())?;
    builder.set_certificate(&cert)?;
    builder.set_private_key(&key)?;
    builder.check_private_key()?;
    // Request the client certificate so we can verify its SHA-256 fingerprint
    // against paired clients; accept self-signed certificates at the TLS layer.
    builder.set_verify_callback(SslVerifyMode::PEER, |_, _| true);
    Ok(Arc::new(builder.build()))
}

async fn serve_http1<I>(io: I, router: Router, meta: ConnMeta)
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + 'static,
{
    let service = hyper::service::service_fn(move |req: Request<Incoming>| {
        let mut router = router.clone();
        let meta = meta.clone();
        async move {
            let (mut parts, body) = req.into_parts();
            parts.extensions.insert(meta);
            let req = Request::from_parts(parts, Body::new(body));
            router.call(req).await
        }
    });
    if let Err(e) = http1::Builder::new().serve_connection(io, service).await {
        debug!("moonlight: HTTP/1 connection closed: {e}");
    }
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/serverinfo", get(handle_serverinfo))
        .route("/pair", get(handle_pair))
        .route("/unpair", get(handle_unpair))
        .route("/applist", get(handle_applist))
        .route("/appasset", get(handle_appasset))
        .route("/launch", get(handle_launch))
        .route("/resume", get(handle_resume))
        .route("/cancel", get(handle_cancel))
        .route("/pin", get(handle_pin_page).post(handle_pin_submit))
        .with_state(state)
}

fn xml_response(body: String) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/xml")],
        body,
    )
        .into_response()
}

fn xml_error(code: u16, msg: &str) -> Response {
    let body = format!(
        "<root status_code=\"{code}\" status_message=\"{}\"/>",
        escape_xml(msg)
    );
    xml_response(body)
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn verify_paired_https(state: &AppState, meta: &ConnMeta) -> Result<(), Response> {
    if !meta.is_https {
        return Err(xml_error(401, "HTTPS required"));
    }
    let Some(fp) = meta.peer_cert_fp.as_deref() else {
        return Err(xml_error(401, "Client certificate required"));
    };
    if !state.clients.is_cert_paired(fp) {
        warn!(
            "moonlight: rejected unpaired HTTPS client cert {}",
            &fp[..fp.len().min(12)]
        );
        return Err(xml_error(401, "Client not paired"));
    }
    Ok(())
}

async fn handle_serverinfo(
    State(state): State<AppState>,
    Extension(meta): Extension<ConnMeta>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let paired = if meta.is_https {
        let by_cert = meta
            .peer_cert_fp
            .as_deref()
            .is_some_and(|fp| state.clients.is_cert_paired(fp));
        let by_id = params
            .get("uniqueid")
            .is_some_and(|id| state.clients.is_id_paired(id));
        if by_cert || by_id {
            "1"
        } else {
            "0"
        }
    } else {
        "0"
    };

    let active_app = state.sessions.current_app_id().await;
    let server_state = if active_app != 0 {
        "SUNSHINE_SERVER_BUSY"
    } else {
        "SUNSHINE_SERVER_FREE"
    };
    let local_ip = meta.local_addr.ip().to_string();

    let xml = format!(
        "<root status_code=\"200\">\
         <hostname>{}</hostname>\
         <appversion>{SERVERINFO_APP_VERSION}</appversion>\
         <GfeVersion>{SERVERINFO_GFE_VERSION}</GfeVersion>\
         <uniqueid>{}</uniqueid>\
         <HttpsPort>{}</HttpsPort>\
         <ExternalPort>{}</ExternalPort>\
         <mac></mac>\
         <MaxLumaPixelsHEVC>1869449984</MaxLumaPixelsHEVC>\
         <LocalIP>{}</LocalIP>\
         <ServerCodecModeSupport>{SERVER_CODEC_MODE_SUPPORT}</ServerCodecModeSupport>\
         <SupportedDisplayMode></SupportedDisplayMode>\
         <PairStatus>{paired}</PairStatus>\
         <currentgame>{active_app}</currentgame>\
         <state>{server_state}</state>\
         </root>",
        escape_xml(&state.hostname),
        state.unique_id,
        state.config.https_port,
        state.config.http_port,
        escape_xml(&local_ip),
    );
    xml_response(xml)
}

async fn handle_pair(
    State(state): State<AppState>,
    Extension(meta): Extension<ConnMeta>,
    Query(mut params): Query<HashMap<String, String>>,
) -> Response {
    if let Some(phrase) = params.remove("phrase") {
        match phrase.as_str() {
            "getservercert" => {
                let Some(client_cert_hex) = params.remove("clientcert") else {
                    return xml_error(400, "Missing clientcert");
                };
                let Some(unique_id) = params.remove("uniqueid") else {
                    return xml_error(400, "Missing uniqueid");
                };
                let Some(salt_hex) = params.remove("salt") else {
                    return xml_error(400, "Missing salt");
                };
                let Ok(cert_bytes) = hex::decode(client_cert_hex) else {
                    return xml_error(400, "Invalid clientcert hex");
                };
                let Ok(client_pem) = String::from_utf8(cert_bytes) else {
                    return xml_error(400, "Invalid clientcert utf8");
                };
                let Ok(salt_vec) = hex::decode(salt_hex) else {
                    return xml_error(400, "Invalid salt hex");
                };
                let Ok(salt) = <[u8; 16]>::try_from(salt_vec.as_slice()) else {
                    return xml_error(400, "Invalid salt length");
                };

                let pin_notify = Arc::new(Notify::new());
                let pending = PendingClient {
                    id: unique_id.clone(),
                    pem: client_pem,
                    salt,
                    pin_notify: pin_notify.clone(),
                    key: None,
                    server_secret: None,
                    server_challenge: None,
                    client_hash: None,
                    since: SystemTime::now(),
                };
                if let Err(e) = state.clients.start_pairing(pending) {
                    return xml_error(500, &e);
                }

                info!(
                    "moonlight: pairing requested by uniqueid={unique_id}; submit PIN at http://{}:{}/pin?uniqueid={unique_id}",
                    meta.local_addr.ip(),
                    state.config.http_port
                );

                tokio::select! {
                    _ = pin_notify.notified() => {}
                    _ = state.shutdown.cancelled() => {
                        return xml_error(503, "Server shutting down");
                    }
                }

                let plaincert = hex::encode(state.clients.server_cert_pem());
                xml_response(format!(
                    "<root status_code=\"200\"><paired>1</paired><plaincert>{plaincert}</plaincert></root>"
                ))
            }
            "pairchallenge" => {
                xml_response("<root status_code=\"200\"><paired>1</paired></root>".to_string())
            }
            other => xml_error(400, &format!("Unknown pair phrase: {other}")),
        }
    } else if let Some(challenge_hex) = params.remove("clientchallenge") {
        let Some(unique_id) = params.remove("uniqueid") else {
            return xml_error(400, "Missing uniqueid");
        };
        let Ok(challenge) = hex::decode(challenge_hex) else {
            return xml_error(400, "Invalid clientchallenge hex");
        };
        match state.clients.client_challenge(&unique_id, challenge) {
            Ok(resp) => xml_response(format!(
                "<root status_code=\"200\"><paired>1</paired><challengeresponse>{}</challengeresponse></root>",
                hex::encode(resp)
            )),
            Err(e) => {
                warn!("moonlight: client_challenge failed: {e}");
                xml_error(400, &e)
            }
        }
    } else if let Some(resp_hex) = params.remove("serverchallengeresp") {
        let Some(unique_id) = params.remove("uniqueid") else {
            return xml_error(400, "Missing uniqueid");
        };
        let Ok(resp) = hex::decode(resp_hex) else {
            return xml_error(400, "Invalid serverchallengeresp hex");
        };
        match state.clients.server_challenge_response(&unique_id, resp) {
            Ok(secret) => xml_response(format!(
                "<root status_code=\"200\"><paired>1</paired><pairingsecret>{}</pairingsecret></root>",
                hex::encode(secret)
            )),
            Err(e) => {
                warn!("moonlight: server_challenge_response failed: {e}");
                xml_error(400, &e)
            }
        }
    } else if let Some(secret_hex) = params.remove("clientpairingsecret") {
        let Some(unique_id) = params.remove("uniqueid") else {
            return xml_error(400, "Missing uniqueid");
        };
        let Ok(secret) = hex::decode(secret_hex) else {
            return xml_error(400, "Invalid clientpairingsecret hex");
        };
        match state
            .clients
            .check_client_pairing_secret(&unique_id, secret)
        {
            Ok(()) => {
                xml_response("<root status_code=\"200\"><paired>1</paired></root>".to_string())
            }
            Err(e) => {
                warn!("moonlight: check_client_pairing_secret failed: {e}");
                xml_error(400, &e)
            }
        }
    } else {
        xml_error(400, "Unknown pair request")
    }
}

async fn handle_unpair() -> Response {
    xml_response("<root status_code=\"200\"/>".to_string())
}

async fn handle_applist(
    State(state): State<AppState>,
    Extension(meta): Extension<ConnMeta>,
) -> Response {
    if let Err(resp) = verify_paired_https(&state, &meta) {
        return resp;
    }
    xml_response(
        "<root status_code=\"200\">\
         <App>\
           <IsHdrSupported>0</IsHdrSupported>\
           <AppTitle>LeafKVM Desktop</AppTitle>\
           <ID>1</ID>\
         </App>\
         </root>"
            .to_string(),
    )
}

async fn handle_appasset(
    State(state): State<AppState>,
    Extension(meta): Extension<ConnMeta>,
) -> Response {
    if let Err(resp) = verify_paired_https(&state, &meta) {
        return resp;
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "image/png")],
        BOXART_PNG,
    )
        .into_response()
}

async fn handle_launch(
    State(state): State<AppState>,
    Extension(meta): Extension<ConnMeta>,
    Query(mut params): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_paired_https(&state, &meta) {
        return resp;
    }
    let app_id: i32 = params
        .remove("appid")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let Some(rikey_hex) = params.remove("rikey") else {
        return xml_error(400, "Missing rikey");
    };
    let Ok(rikey) = hex::decode(rikey_hex) else {
        return xml_error(400, "Invalid rikey hex");
    };
    let Some(rikeyid_str) = params.remove("rikeyid") else {
        return xml_error(400, "Missing rikeyid");
    };
    let Ok(rikeyid) = rikeyid_str.parse::<i64>() else {
        return xml_error(400, "Invalid rikeyid");
    };

    state
        .sessions
        .launch(
            app_id,
            SessionKeys {
                remote_input_key: rikey,
                remote_input_key_id: rikeyid,
            },
        )
        .await;

    let host = rtsp_host(meta.local_addr.ip());
    xml_response(format!(
        "<root status_code=\"200\">\
         <gamesession>1</gamesession>\
         <sessionUrl0>rtsp://{host}:{}</sessionUrl0>\
         </root>",
        state.config.rtsp_port
    ))
}

async fn handle_resume(
    State(state): State<AppState>,
    Extension(meta): Extension<ConnMeta>,
    Query(mut params): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_paired_https(&state, &meta) {
        return resp;
    }
    let Some(rikey_hex) = params.remove("rikey") else {
        return xml_error(400, "Missing rikey");
    };
    let Ok(rikey) = hex::decode(rikey_hex) else {
        return xml_error(400, "Invalid rikey hex");
    };
    let Some(rikeyid_str) = params.remove("rikeyid") else {
        return xml_error(400, "Missing rikeyid");
    };
    let Ok(rikeyid) = rikeyid_str.parse::<i64>() else {
        return xml_error(400, "Invalid rikeyid");
    };

    state
        .sessions
        .resume(SessionKeys {
            remote_input_key: rikey,
            remote_input_key_id: rikeyid,
        })
        .await;

    let host = rtsp_host(meta.local_addr.ip());
    xml_response(format!(
        "<root status_code=\"200\">\
         <resume>1</resume>\
         <sessionUrl0>rtsp://{host}:{}</sessionUrl0>\
         </root>",
        state.config.rtsp_port
    ))
}

async fn handle_cancel(
    State(state): State<AppState>,
    Extension(meta): Extension<ConnMeta>,
) -> Response {
    if let Err(resp) = verify_paired_https(&state, &meta) {
        return resp;
    }
    state.sessions.stop().await;
    xml_response("<root status_code=\"200\"><cancel>1</cancel></root>".to_string())
}

async fn handle_pin_page(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Html<String> {
    let uid = params
        .get("uniqueid")
        .cloned()
        .or_else(|| state.clients.pending_ids().into_iter().next())
        .unwrap_or_default();
    let html = format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>LeafKVM Moonlight PIN</title></head>\
         <body style='font-family:sans-serif;max-width:420px;margin:40px auto'>\
         <h2>LeafKVM Moonlight Pairing</h2>\
         <form method='POST' action='/pin'>\
           <label>Unique ID: <input name='uniqueid' value='{}' style='width:100%'/></label><br><br>\
           <label>4-Digit PIN: <input name='pin' autofocus pattern='[0-9]{{4}}' maxlength='4' required/></label><br><br>\
           <button type='submit'>Pair</button>\
         </form></body></html>",
        escape_xml(&uid)
    );
    Html(html)
}

async fn handle_pin_submit(
    State(state): State<AppState>,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Response {
    let unique_id = form.get("uniqueid").map(String::as_str).unwrap_or("");
    let Some(pin) = form.get("pin") else {
        return (StatusCode::BAD_REQUEST, "Missing pin").into_response();
    };
    match state.clients.register_pin(unique_id, pin) {
        Ok(()) => (StatusCode::OK, "PIN accepted. Pairing in progress.").into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

fn rtsp_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}
