// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTP server: the JSON auth endpoints, the single-shot protobuf request
//! endpoint, the WebSocket upgrade for realtime sessions, and the built web
//! UI — on a TCP listener (token auth), the same routes again over TLS, and
//! a private local UNIX socket (implicitly the full tier, no web UI).
//!
//! Transports for the shared protocol:
//!   POST /api/request   one Request in, one Response out; no realtime
//!   GET  /api/ws        one channel selected by ?channel=rpc|input|terminal
//!                       (default rpc; ?subscribe=false disables RPC pushes)
//!   WebRTC data channel matching label, same handler; POST /api/webrtc/* signaling
//!
//! Plus the separate realtime plane (its own protocol, realtime.proto):
//!   GET  /api/rt        media streaming over WebSocket (realtime.rs)
//!
//! And one route that needs no token at all:
//!   GET  /api/status    is the daemon up, which grant paths are open,
//!                       and the language to render pre-login pages in
//!
//! Everything outside /api is the web UI (see [`with_web_ui`]).

use std::net::SocketAddr;
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::ws::{self, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, head, post};
use axum::{Extension, Json, Router};
use axum_server::tls_openssl::{OpenSSLAcceptor, OpenSSLConfig};
use color_eyre::eyre::{self, WrapErr};
use futures_util::{SinkExt as _, StreamExt as _};
use leafkvm_common::proto::{self, ErrorCode as Code, LoginMethod};
use prost::Message as _;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, UnixListener};
use tokio_util::sync::CancellationToken;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};

use crate::auth::manual_auth;
use crate::auth::{self, Tier};
use crate::config;
use crate::dispatch::{self, AppState, Caller};
use crate::files;
use crate::transport::frontend::with_web_ui;
use crate::transport::{channel, realtime, webrtc};

/// Handler state: the shared core plus how this listener authenticates.
#[derive(Clone)]
struct HttpState {
    app: AppState,
    /// Tier granted to every request with no token. Set only on the local
    /// UNIX socket, whose 0600 file mode already restricts callers; None =
    /// access token required.
    implicit_tier: Option<Tier>,
}

/// Request body cap for the credential-less auth endpoints: their JSON
/// holds a password and a short token name, and an oversized name must not
/// reach the on-screen dialog (whose event would exceed the GUI session's
/// frame limit) or the token store.
const AUTH_BODY_LIMIT: usize = 4 * 1024;

fn router(state: HttpState) -> Router {
    Router::new()
        .route("/api/status", get(status))
        .route(
            "/api/auth/password",
            password_login_route(auth::login_limit::shared()),
        )
        .route(
            "/api/auth/manual",
            post(manual_auth_token).layer(DefaultBodyLimit::max(AUTH_BODY_LIMIT)),
        )
        .route("/api/request", post(handle_request))
        .route("/api/file/download", get(file_download))
        .route("/api/keyboard-layouts/{id}", get(keyboard_layout))
        .route(
            "/api/file/upload/{upload_id}",
            head(upload_head).patch(upload_patch),
        )
        .route("/api/ws", get(ws_upgrade))
        .route("/api/rt", get(rt_upgrade))
        .route("/api/webrtc/offer", post(webrtc_offer))
        .route("/api/webrtc/candidate", post(webrtc_candidate))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

// ---- Listeners -------------------------------------------------------------

pub async fn bind(addr: SocketAddr) -> eyre::Result<TcpListener> {
    let listener = TcpListener::bind(addr)
        .await
        .wrap_err_with(|| format!("failed to bind {addr}"))?;
    info!("http listening on {}", listener.local_addr()?);
    Ok(listener)
}

/// Runs the HTTP server until `shutdown` is cancelled; supervised as a
/// fatal task.
pub async fn serve(
    listener: TcpListener,
    frontend_dir: Option<PathBuf>,
    state: AppState,
    shutdown: CancellationToken,
) -> eyre::Result<()> {
    let app = network_router(state, frontend_dir);

    // with_connect_info: manual_auth_token shows the client's IP on the
    // device screen.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { shutdown.cancelled().await })
    .await
    .wrap_err("http server stopped")
}

/// Serve the same routes as [`serve`] over TLS. Watches config and stored cert
/// files, hot-reloading certs in place without dropping the port and
/// stopping/starting the listener when TLS is disabled or enabled.
pub async fn serve_tls(
    bind: SocketAddr,
    frontend_dir: Option<PathBuf>,
    state: AppState,
    shutdown: CancellationToken,
) -> eyre::Result<()> {
    let app = network_router(state, frontend_dir);
    // The mode is a config field; the stored pair is not, so both have to
    // be watched.
    let mut config_rx = config::subscribe();
    let mut files_rx = config::tls_files::subscribe();
    let mut last_tls_key = tls_config_key(&config_rx.borrow_and_update());

    loop {
        let tls = match material().await? {
            Some((cert, key)) => OpenSSLConfig::from_pem(&cert, &key)
                .inspect_err(|e| warn!("stored TLS material is unusable: {e}"))
                .ok(),
            None => {
                info!("TLS is disabled");
                None
            }
        };
        let Some(tls) = tls else {
            // Stay down until mode or stored material changes.
            if tls_changed(&mut config_rx, &mut files_rx, &mut last_tls_key, &shutdown).await? {
                continue;
            }
            return Ok(());
        };

        let handle = axum_server::Handle::new();
        let server = axum_server::bind(bind)
            .handle(handle.clone())
            .acceptor(OpenSSLAcceptor::new(tls.clone()))
            .serve(
                app.clone()
                    .into_make_service_with_connect_info::<SocketAddr>(),
            );
        tokio::pin!(server);
        info!("https listening on {bind}");

        loop {
            tokio::select! {
                result = &mut server => return result.wrap_err("https server stopped"),
                _ = shutdown.cancelled() => {
                    handle.graceful_shutdown(Some(GRACEFUL_SHUTDOWN));
                    let _ = server.await;
                    return Ok(());
                }
                changed = watch_tls(&mut config_rx, &mut files_rx, &mut last_tls_key) => {
                    changed?;
                    match material().await? {
                        // Same port, new context: a certificate change must
                        // not drop the session of whoever is fixing the
                        // device over this very connection.
                        Some((cert, key)) => match tls.reload_from_pem(&cert, &key) {
                            Ok(()) => info!("reloaded the HTTPS certificate"),
                            Err(e) => warn!("new TLS material is unusable, keeping the old one: {e}"),
                        },
                        None => {
                            info!("TLS was disabled; stopping the HTTPS listener");
                            handle.graceful_shutdown(Some(GRACEFUL_SHUTDOWN));
                            let _ = (&mut server).await;
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// How long in-flight HTTPS requests get to finish when the listener is
/// taken down (TLS disabled, or daemon shutdown).
const GRACEFUL_SHUTDOWN: Duration = Duration::from_secs(1);

/// [`config::tls_files::material`] off the async workers — it reads files
/// and, on the first self-signed use, generates an RSA key.
async fn material() -> eyre::Result<Option<(Vec<u8>, Vec<u8>)>> {
    tokio::task::spawn_blocking(config::tls_files::material)
        .await
        .wrap_err("TLS material task panicked")
}

/// Config fields that affect the active HTTPS certificate (mode + hostname for
/// self-signed SANs). Unrelated config writes must not reload OpenSSL PEMs.
fn tls_config_key(cfg: &proto::DeviceConfig) -> (i32, String) {
    let mode = cfg.tls.as_ref().map_or(0, |tls| tls.mode);
    let hostname = config::hostname(cfg.network.as_ref());
    (mode, hostname)
}

async fn watch_tls(
    config_rx: &mut tokio::sync::watch::Receiver<proto::DeviceConfig>,
    files_rx: &mut tokio::sync::watch::Receiver<u64>,
    last_key: &mut (i32, String),
) -> eyre::Result<()> {
    loop {
        tokio::select! {
            result = config_rx.changed() => {
                result.wrap_err("config watch closed")?;
                let next_key = tls_config_key(&config_rx.borrow_and_update());
                if next_key != *last_key {
                    *last_key = next_key;
                    return Ok(());
                }
            }
            result = files_rx.changed() => {
                result.wrap_err("TLS file watch closed")?;
                return Ok(());
            }
        }
    }
}

async fn tls_changed(
    config_rx: &mut tokio::sync::watch::Receiver<proto::DeviceConfig>,
    files_rx: &mut tokio::sync::watch::Receiver<u64>,
    last_key: &mut (i32, String),
    shutdown: &CancellationToken,
) -> eyre::Result<bool> {
    tokio::select! {
        _ = shutdown.cancelled() => Ok(false),
        result = watch_tls(config_rx, files_rx, last_key) => result.map(|()| true),
    }
}

fn network_router(state: AppState, frontend_dir: Option<PathBuf>) -> Router {
    let app = router(HttpState {
        app: state,
        implicit_tier: None,
    });
    match frontend_dir {
        Some(dir) => with_web_ui(app, dir),
        None => app,
    }
}

/// The local control plane: the same protocol on a private (0600) UNIX
/// socket with every request implicitly at the full tier, so on-device
/// tools don't juggle tokens. Supervised as a fatal task — losing it leaves the
/// daemon unmanageable from the device itself.
pub fn bind_local(path: &Path) -> eyre::Result<UnixListener> {
    let listener = uds_bind_private(path)
        .wrap_err_with(|| format!("failed to bind control socket {}", path.display()))?;
    info!("control socket listening on {}", path.display());
    Ok(listener)
}

pub async fn serve_local(
    listener: UnixListener,
    state: AppState,
    shutdown: CancellationToken,
) -> eyre::Result<()> {
    let app = router(HttpState {
        app: state,
        implicit_tier: Some(Tier::Full),
    });

    axum::serve(listener, app)
        .with_graceful_shutdown(async move { shutdown.cancelled().await })
        .await
        .wrap_err("control socket server stopped")
}

/// Bind a UNIX socket whose file is 0600 from the start: fchmod before bind
/// so there is no world-accessible window (tokio#4422 workaround).
fn uds_bind_private(path: &Path) -> eyre::Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(path); // stale socket from a previous run
    let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
    if unsafe { libc::fchmod(socket.as_raw_fd(), 0o600) } == -1 {
        return Err(std::io::Error::last_os_error().into());
    }
    socket.bind(&socket2::SockAddr::unix(path)?)?;
    socket.listen(10)?;
    socket.set_nonblocking(true)?;
    Ok(UnixListener::from_std(socket.into())?)
}

// ---- Authentication --------------------------------------------------------

/// Unauthenticated liveness and pre-login probe (auth methods, preferred
/// language, HTTPS status).
async fn status() -> Response {
    // None = "auto", where the browser's own detection stands. Only
    // preferred_language is ours to state; last_webpage_language is the
    // browser's own value echoed back for the on-screen GUI.
    let language = config::read()
        .system
        .as_ref()
        .and_then(|s| s.language.as_ref())
        .and_then(|l| l.preferred_language.clone());

    let sign_in = auth::sign_in();
    Json(serde_json::json!({
        "ok": true,
        // How sign-in works now (auth::sign_in): open access, or approval
        // on the device screen and/or passwords.
        "openAccess": sign_in.open_access,
        "approval": !sign_in.open_access && sign_in.approval,
        "passwordAuth": !sign_in.open_access && sign_in.password,
        // Whether a request without a password can succeed now.
        "manualAuth": sign_in.open_access || (sign_in.approval && crate::gui::connected()),
        "language": language,
        "httpsEnabled": config::tls_files::https_enabled(),
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct TokenRequest {
    password: String,
    /// Label stored with the token, e.g. "laptop firefox".
    #[serde(default)]
    name: String,
}

fn password_login_route<S>(
    limiter: std::sync::Arc<auth::login_limit::LoginLimiter>,
) -> axum::routing::MethodRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    post(issue_token).layer((DefaultBodyLimit::max(AUTH_BODY_LIMIT), Extension(limiter)))
}

/// Plain-JSON (not protobuf) password -> persistent token exchange.
async fn issue_token(
    Extension(limiter): Extension<std::sync::Arc<auth::login_limit::LoginLimiter>>,
    peer: Result<ConnectInfo<SocketAddr>, axum::extract::rejection::ExtensionRejection>,
    Json(req): Json<TokenRequest>,
) -> Response {
    // Trust only socket metadata, never user-supplied forwarding headers.
    let peer = peer
        .ok()
        .map(|ConnectInfo(addr)| auth::login_limit::canonical_ip(addr.ip()));
    let permit = match limiter.acquire(peer) {
        Ok(permit) => permit,
        Err(wait) => return rate_limited(wait, "too many login attempts, please try again later"),
    };
    // Hold admission inside the blocking job even if the caller disconnects;
    // it ends with the check, before any wait for approval.
    let password = req.password;
    let outcome = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        auth::check_password(&password)
    })
    .await;
    let tier = match outcome {
        Ok(Some(tier)) => tier,
        Ok(None) => {
            return api_error(
                StatusCode::UNAUTHORIZED,
                Code::PermissionDenied,
                "wrong password",
                "",
            )
        }
        Err(e) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                Code::Unspecified,
                "login failed",
                e.to_string(),
            )
        }
    };
    granted(tier, &req.name, LoginMethod::Password)
}

/// A new token for `tier`. The tier travels as its name ("full" /
/// "control" / "read_only"); it has no numeric form. The login method goes
/// with it, for the client to keep: neither changes while the token lives.
fn granted(tier: auth::Tier, name: &str, method: LoginMethod) -> Response {
    let token = auth::mint(tier, name, method);
    let login_method = match method {
        LoginMethod::OpenAccess => Some("open_access"),
        LoginMethod::Approval => Some("approval"),
        LoginMethod::Password => Some("password"),
        LoginMethod::Unspecified => None,
    };
    Json(serde_json::json!({
        "token": token,
        "tier": tier.to_string(),
        "login_method": login_method,
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct ManualTokenRequest {
    /// Label stored with the token, e.g. "laptop firefox".
    #[serde(default)]
    name: String,
    /// The tier asked for ("read_only", "control", "full"). Open access
    /// grants it (full when absent); approval shows it preselected on the
    /// screen and the person there grants what they choose.
    #[serde(default)]
    tier: Option<String>,
}

fn rate_limited(wait: std::time::Duration, message: &str) -> Response {
    let seconds = (wait.as_secs() + u64::from(wait.subsec_nanos() != 0)).max(1);
    let error = crate::error::new(Code::Busy, message, "");
    let mut body = serde_json::to_value(error).expect("an Error serializes");
    body["retryAfterSeconds"] = seconds.into();
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, seconds.to_string())],
        Json(body),
    )
        .into_response()
}

/// Token grant without a password. Open access (the `auth_settings`
/// property): granted at once, rate-limited like password logins.
/// Otherwise screen-confirmed (see `manual_auth`) while approval is on:
/// parks until an on-screen decision or timeout; aborting the HTTP request
/// drops the future and withdraws the dialog. Refused with approval off.
async fn manual_auth_token(
    addr: Result<ConnectInfo<SocketAddr>, axum::extract::rejection::ExtensionRejection>,
    Json(req): Json<ManualTokenRequest>,
) -> Response {
    // Trust only socket metadata, never user-supplied forwarding headers.
    let peer = addr
        .ok()
        .map(|ConnectInfo(a)| auth::login_limit::canonical_ip(a.ip()));
    let requested = match req.tier.as_deref().filter(|t| !t.is_empty()) {
        None => None,
        Some(name) => match name.parse::<auth::Tier>() {
            Ok(tier) => Some(tier),
            Err(_) => {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    Code::InvalidArgument,
                    "unknown tier",
                    format!("tier must be read_only, control or full, got {name:?}"),
                )
            }
        },
    };
    let sign_in = auth::sign_in();
    if sign_in.open_access {
        // Every grant writes a token to disk: keep a flood of them to the
        // password logins' pace.
        if let Err(wait) = auth::login_limit::shared().acquire(peer) {
            return rate_limited(wait, "too many access requests");
        }
        // Marked as open access's: revoked when it is turned off.
        let tier = requested.unwrap_or(auth::Tier::Full);
        return granted(tier, &req.name, LoginMethod::OpenAccess);
    }
    if !sign_in.approval {
        return api_error(
            StatusCode::FORBIDDEN,
            Code::PermissionDenied,
            "approval on the device screen is off",
            "",
        );
    }
    await_approval(peer, &req.name, requested).await
}

/// Park the request on the device screen until it is approved (a token
/// for the tier the person picked), rejected or timed out. Aborting the
/// HTTP request drops the future and withdraws the dialog.
async fn await_approval(
    peer: Option<std::net::IpAddr>,
    name: &str,
    requested: Option<auth::Tier>,
) -> Response {
    let pending = match manual_auth::request(peer, name, requested) {
        Ok(pending) => pending,
        Err(manual_auth::Refused::NoGui) => {
            return api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                Code::Busy,
                "no on-screen GUI connected",
                "",
            )
        }
        Err(manual_auth::Refused::Busy) => {
            return api_error(
                StatusCode::CONFLICT,
                Code::Busy,
                "another access request is waiting on the device screen",
                "",
            )
        }
        Err(manual_auth::Refused::Limited(wait)) => {
            return rate_limited(wait, "too many rejected access requests")
        }
    };
    // Timing out drops the parked request, which withdraws its dialog.
    let Ok(decision) = tokio::time::timeout(manual_auth::TIMEOUT, pending.decision()).await else {
        return api_error(
            StatusCode::FORBIDDEN,
            Code::PermissionDenied,
            "not approved on the device screen in time",
            "",
        );
    };
    match decision {
        Some(manual_auth::Decision::Approved(tier)) => granted(tier, name, LoginMethod::Approval),
        Some(manual_auth::Decision::Rejected) => api_error(
            StatusCode::FORBIDDEN,
            Code::PermissionDenied,
            "rejected on screen",
            "",
        ),
        None => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            Code::Busy,
            "on-screen GUI disconnected",
            "",
        ),
    }
}

/// Token from `Authorization: Bearer`, or else `fallback`: the token a
/// browser passes where it cannot set headers ([`ws_protocol_token`] for
/// WebSockets, [`download_cookie_token`] for `<a href>` downloads). Tokens
/// never travel in the URL, which proxies and browsers record. On the local
/// socket the listener's implicit tier wins over any token, and only that
/// socket ever yields `Caller::local`.
fn authenticate(
    state: &HttpState,
    headers: &HeaderMap,
    fallback: Option<&str>,
) -> Result<Caller, StatusCode> {
    let local = state.implicit_tier.is_some();
    if let Some(tier) = state.implicit_tier {
        return Ok(Caller {
            tier,
            local,
            token_sha256: None,
            revoked: CancellationToken::new(),
            connection: None,
        });
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let token = bearer.or(fallback).ok_or(StatusCode::UNAUTHORIZED)?;
    let (tier, revoked) = auth::verify(token).ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Caller {
        tier,
        local,
        token_sha256: Some(auth::sha256_hex(token).into()),
        revoked,
        connection: None,
    })
}

/// A failed call: the wire Error (common.proto) as the JSON body, the
/// same shape a protobuf Response.error has.
fn api_error(status: StatusCode, code: Code, message: &str, detail: impl Into<String>) -> Response {
    (status, Json(crate::error::new(code, message, detail))).into_response()
}

fn unauthorized(status: StatusCode) -> Response {
    api_error(
        status,
        Code::PermissionDenied,
        "not authorized",
        "a valid access token is required",
    )
}

fn file_api_error(status: StatusCode, code: Code, e: &files::Error) -> Response {
    api_error(status, code, &e.message, e.detail.clone())
}

// ---- Single-shot requests --------------------------------------------------

/// One `Request` in, one `Response` out. Binary protobuf by default;
/// `Content-Type: application/json` switches both directions to ProtoJSON
/// (handy with curl).
async fn handle_request(
    State(state): State<HttpState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let caller = match authenticate(&state, &headers, None) {
        Ok(caller) => caller,
        Err(status) => return unauthorized(status),
    };
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));

    let request: proto::Request = if json {
        match serde_json::from_slice(&body) {
            Ok(request) => request,
            Err(e) => {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    Code::InvalidArgument,
                    "undecodable request",
                    e.to_string(),
                )
            }
        }
    } else {
        match proto::Request::decode(body.as_ref()) {
            Ok(request) => request,
            Err(e) => {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    Code::InvalidArgument,
                    "undecodable request",
                    e.to_string(),
                )
            }
        }
    };

    let response = dispatch::handle(&state.app, &caller, request, None).await;
    if json {
        Json(response).into_response()
    } else {
        (
            [(header::CONTENT_TYPE, "application/x-protobuf")],
            response.encode_to_vec(),
        )
            .into_response()
    }
}

// ---- File store data planes (see files.proto) ------------------------------

/// The tus-style offset header shared by HEAD and PATCH.
const UPLOAD_OFFSET: &str = "Upload-Offset";

#[derive(serde::Deserialize)]
struct DownloadQuery {
    path: String,
}

/// Cookie carrying the token of a browser `<a href>` download, which
/// cannot set headers. The UI sets it scoped to `Path=/api/file/download`
/// and SameSite=Strict, and only [`file_download`] reads it, so it never
/// authenticates anything else.
const DOWNLOAD_COOKIE: &str = "leafkvm_dl";

fn download_cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| (name == DOWNLOAD_COOKIE).then_some(value))
}

/// Byte range to serve; `Slice` bounds are inclusive.
enum RangeSpec {
    Full,
    Slice(u64, u64),
    Unsatisfiable,
}

/// Single-range `bytes=` parser. Malformed or multi-range headers fall
/// back to the full body (per RFC 9110 a server may ignore Range).
fn parse_range(header: Option<&str>, size: u64) -> RangeSpec {
    let Some(spec) = header.and_then(|h| h.strip_prefix("bytes=")) else {
        return RangeSpec::Full;
    };
    if spec.contains(',') {
        return RangeSpec::Full;
    }
    let Some((first, last)) = spec.split_once('-') else {
        return RangeSpec::Full;
    };
    if first.is_empty() {
        // Suffix form: the last N bytes.
        let Ok(n) = last.parse::<u64>() else {
            return RangeSpec::Full;
        };
        if n == 0 || size == 0 {
            return RangeSpec::Unsatisfiable;
        }
        return RangeSpec::Slice(size.saturating_sub(n), size - 1);
    }
    let Ok(start) = first.parse::<u64>() else {
        return RangeSpec::Full;
    };
    if start >= size {
        return RangeSpec::Unsatisfiable;
    }
    let end = if last.is_empty() {
        size - 1
    } else {
        match last.parse::<u64>() {
            Ok(end) if end >= start => end.min(size - 1),
            _ => return RangeSpec::Full,
        }
    };
    RangeSpec::Slice(start, end)
}

/// GET /api/file/download?path=<store path>: streams a regular file with
/// plain HTTP range resumption. Control tier, like `read_file`.
async fn file_download(
    State(state): State<HttpState>,
    Query(query): Query<DownloadQuery>,
    headers: HeaderMap,
) -> Response {
    let revoked = match authenticate(&state, &headers, download_cookie_token(&headers)) {
        Err(status) => return unauthorized(status),
        Ok(caller) if !caller.tier.allows(Tier::Control) => {
            return api_error(
                StatusCode::FORBIDDEN,
                Code::PermissionDenied,
                "downloads need the control tier",
                "",
            )
        }
        Ok(caller) => caller.revoked,
    };
    let (file, size, mtime_ms, name) = match files::open_download(&query.path) {
        Ok(found) => found,
        Err(e) => return file_api_error(StatusCode::NOT_FOUND, Code::Unspecified, &e),
    };
    let etag = format!("\"{size}-{mtime_ms}\"");
    // If-Range mismatch (the file changed since the client's first
    // chunk): serve the full body instead of a stale-offset slice.
    let range_applies = headers
        .get(header::IF_RANGE)
        .is_none_or(|v| v.to_str().is_ok_and(|v| v == etag));
    let range = range_applies
        .then(|| headers.get(header::RANGE).and_then(|v| v.to_str().ok()))
        .flatten();
    let (start, end_excl, partial) = match parse_range(range, size) {
        RangeSpec::Full => (0, size, false),
        RangeSpec::Slice(start, end) => (start, end + 1, true),
        RangeSpec::Unsatisfiable => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(axum::body::Body::empty())
                .expect("static response builds");
        }
    };

    // The store handed us the open file, so no second lookup can land
    // somewhere else between the check and the read.
    let mut file = tokio::fs::File::from_std(file);
    if start > 0 {
        if let Err(e) = file.seek(std::io::SeekFrom::Start(start)).await {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                Code::Unspecified,
                "failed to seek the file",
                e.to_string(),
            );
        }
    }
    let len = end_excl - start;
    let filename: String = name
        .chars()
        .map(|c| {
            if c == '"' || c == '\\' || (c as u32) < 0x20 {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut response = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, len)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, etag)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        );
    if partial {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", end_excl - 1),
        );
    }
    // Cut short when the token is revoked: the body then ends before its
    // Content-Length, which the client sees as a failed transfer.
    let stream =
        tokio_util::io::ReaderStream::new(file.take(len)).take_until(revoked.cancelled_owned());
    response
        .body(axum::body::Body::from_stream(stream))
        .expect("download response builds")
}

fn upload_denied(state: &HttpState, headers: &HeaderMap) -> Option<Response> {
    match authenticate(state, headers, None) {
        Err(status) => Some(unauthorized(status)),
        Ok(caller) if !caller.tier.allows(Tier::Full) => Some(api_error(
            StatusCode::FORBIDDEN,
            Code::PermissionDenied,
            "uploads need the full tier",
            "",
        )),
        Ok(_) => None,
    }
}

async fn upload_head(
    State(state): State<HttpState>,
    UrlPath(upload_id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(response) = upload_denied(&state, &headers) {
        return response;
    }
    let Some(session) = files::upload::get(&upload_id) else {
        return no_such_upload();
    };
    match files::upload::committed(&session) {
        Ok(offset) => (StatusCode::OK, [(UPLOAD_OFFSET, offset.to_string())]).into_response(),
        Err(_) => no_such_upload(),
    }
}

/// One keyboard layout's typing table (input/layouts.rs) for the web UI:
/// the characters `keyboard::type` can type with it, and their keys. Static
/// data, but like everything but /api/status it takes a token (any tier).
async fn keyboard_layout(
    State(state): State<HttpState>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(status) = authenticate(&state, &headers, None) {
        return unauthorized(status);
    }
    match crate::input::layout_json(&id) {
        Some(json) => ([(header::CONTENT_TYPE, "application/json")], json).into_response(),
        None => api_error(
            StatusCode::NOT_FOUND,
            Code::InvalidArgument,
            "no such keyboard layout",
            id,
        ),
    }
}

fn no_such_upload() -> Response {
    api_error(
        StatusCode::NOT_FOUND,
        Code::InvalidArgument,
        "no such upload",
        "it finished, was cancelled, or the device restarted",
    )
}

/// PATCH /api/file/upload/{id}: stream bytes at the committed offset; aborting
/// pauses with committed bytes kept.
async fn upload_patch(
    State(state): State<HttpState>,
    UrlPath(upload_id): UrlPath<String>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Response {
    if let Some(response) = upload_denied(&state, &headers) {
        return response;
    }
    let Some(session) = files::upload::get(&upload_id) else {
        return no_such_upload();
    };
    if let Err(e) = files::upload::check_no_download() {
        return file_api_error(StatusCode::CONFLICT, Code::Busy, &e);
    }
    let offset = headers
        .get(UPLOAD_OFFSET)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let Some(offset) = offset else {
        return api_error(
            StatusCode::BAD_REQUEST,
            Code::InvalidArgument,
            "missing or invalid Upload-Offset",
            "",
        );
    };
    let Ok(_writer) = session.writer.try_lock() else {
        return api_error(
            StatusCode::CONFLICT,
            Code::Busy,
            "another writer holds this upload",
            "",
        );
    };
    let committed = match files::upload::committed(&session) {
        Ok(committed) => committed,
        Err(_) => return no_such_upload(),
    };
    if offset != committed {
        let error = api_error(
            StatusCode::CONFLICT,
            Code::InvalidArgument,
            "Upload-Offset does not match the committed offset",
            "",
        );
        return ([(UPLOAD_OFFSET, committed.to_string())], error).into_response();
    }

    let mut file = match files::upload::open_append(&session) {
        Ok(file) => tokio::fs::File::from_std(file),
        Err(e) => return write_failed(e),
    };
    let mut pos = committed;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(bytes) = chunk else {
            // Client aborted the body: that is a pause, and nobody will
            // read this response anyway.
            return api_error(
                StatusCode::BAD_REQUEST,
                Code::Unspecified,
                "upload body aborted",
                "",
            );
        };
        if pos + bytes.len() as u64 > session.declared {
            return api_error(
                StatusCode::BAD_REQUEST,
                Code::InvalidArgument,
                "body exceeds the declared size",
                "",
            );
        }
        files::upload::note_write();
        if let Err(e) = file.write_all(&bytes).await {
            return write_failed(e);
        }
        pos += bytes.len() as u64;
    }
    if let Err(e) = file.flush().await {
        return write_failed(e);
    }
    drop(file);
    if pos == session.declared {
        if let Err(e) = files::upload::finalize(&session) {
            return file_api_error(StatusCode::INTERNAL_SERVER_ERROR, Code::Unspecified, &e);
        }
    }
    (StatusCode::NO_CONTENT, [(UPLOAD_OFFSET, pos.to_string())]).into_response()
}

fn write_failed(e: impl std::fmt::Display) -> Response {
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        Code::Unspecified,
        "failed to write the upload",
        e.to_string(),
    )
}

// ---- WebRTC signaling ------------------------------------------------------
//
// Standalone JSON API, deliberately outside the protobuf protocol: the
// peer connection has to exist before any protobuf transport over it can.

#[derive(serde::Deserialize)]
struct WebrtcOfferRequest {
    /// Plain SDP text, no JSON session-description wrapping.
    offer_sdp: String,
    #[serde(default)]
    supports_chroma444: bool,
}

/// SDP offer in, SDP answer out. The answer carries every server
/// candidate — the server never trickles. The connection acts at the
/// calling token's tier; a data channel labeled "rpc" on it behaves
/// exactly like a WebSocket session.
async fn webrtc_offer(
    State(state): State<HttpState>,
    headers: HeaderMap,
    Json(req): Json<WebrtcOfferRequest>,
) -> Response {
    let caller = match authenticate(&state, &headers, None) {
        Ok(caller) => caller,
        Err(status) => return unauthorized(status),
    };
    match webrtc::connect(state.app, caller, &req.offer_sdp, req.supports_chroma444).await {
        Ok((connection_id, answer_sdp)) => Json(serde_json::json!({
            "connection_id": connection_id,
            "answer_sdp": answer_sdp,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(crate::error::report("WebRTC offer rejected", &e)),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct WebrtcCandidateRequest {
    connection_id: String,
    /// The SDP "candidate:..." attribute line (RTCIceCandidate.candidate).
    candidate: String,
}

async fn webrtc_candidate(
    State(state): State<HttpState>,
    headers: HeaderMap,
    Json(req): Json<WebrtcCandidateRequest>,
) -> Response {
    if let Err(status) = authenticate(&state, &headers, None) {
        return unauthorized(status);
    }
    signal_outcome(
        "ICE candidate rejected",
        webrtc::add_remote_candidate(&req.connection_id, &req.candidate).await,
    )
}

fn signal_outcome(label: &str, result: eyre::Result<()>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(crate::error::report(label, &e)),
        )
            .into_response(),
    }
}

// ---- Realtime sessions -----------------------------------------------------

/// Browsers hide failed upgrade responses. Upgrade without starting a session,
/// then send our private auth-failure code so the UI can forget the token.
fn websocket_unauthorized(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|mut socket| async move {
        let _ = socket
            .send(ws::Message::Close(Some(ws::CloseFrame {
                code: 4401,
                reason: "not authorized".into(),
            })))
            .await;
    })
}

/// Subprotocol every browser WebSocket offers and the server selects.
const WS_PROTOCOL: &str = "leafkvm";
/// Browsers cannot set headers on a WebSocket, so they offer the token as
/// a second subprotocol `leafkvm.token.<token>` next to [`WS_PROTOCOL`].
/// The server only ever selects [`WS_PROTOCOL`], so the token is not
/// echoed back.
const WS_TOKEN_PROTOCOL_PREFIX: &str = "leafkvm.token.";

fn ws_protocol_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .find_map(|p| p.trim().strip_prefix(WS_TOKEN_PROTOCOL_PREFIX))
}

#[derive(serde::Deserialize)]
struct WsQuery {
    /// One socket owns one application channel; defaults to rpc.
    channel: Option<String>,
    /// "1" marks the on-device GUI's session (see gui.rs).
    local: Option<String>,
    /// `false` drops the session's server-push side: no property burst,
    /// no update/event fan-out — only responses to this client's own
    /// requests. Applies only to rpc; default true.
    subscribe: Option<bool>,
}

async fn ws_upgrade(
    State(state): State<HttpState>,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Selected before authenticating: a browser that offered subprotocols
    // fails a handshake that selects none, and would miss the 4401 close.
    let ws = ws.protocols([WS_PROTOCOL]);
    let caller = match authenticate(&state, &headers, ws_protocol_token(&headers)) {
        Ok(caller) => caller,
        Err(_) => return websocket_unauthorized(ws),
    };
    // ?local=1 claims the local-GUI role, trusted only because nothing
    // but the 0600 control socket can carry it — over TCP it is refused
    // rather than ignored, so a misconfigured GUI fails loudly instead of
    // silently never receiving its dialogs.
    let local_gui = query.local.as_deref() == Some("1");
    if local_gui && state.implicit_tier.is_none() {
        return api_error(
            StatusCode::FORBIDDEN,
            Code::PermissionDenied,
            "local=1 is only accepted on the control socket",
            "",
        );
    }
    let Some(mut kind) = channel::Kind::from_label(query.channel.as_deref().unwrap_or("rpc"))
    else {
        return api_error(
            StatusCode::BAD_REQUEST,
            Code::InvalidArgument,
            "unknown channel",
            "",
        );
    };
    if matches!(kind, channel::Kind::Rpc { .. }) {
        kind = channel::Kind::Rpc {
            subscribe: query.subscribe.unwrap_or(true),
        };
    } else if local_gui || query.subscribe.is_some() {
        return api_error(
            StatusCode::BAD_REQUEST,
            Code::InvalidArgument,
            "local and subscribe apply only to rpc",
            "",
        );
    }
    if !kind.allowed(&caller) {
        return ws.on_upgrade(|mut socket| async move {
            let _ = socket
                .send(ws::Message::Close(Some(ws::CloseFrame {
                    code: 4403,
                    reason: "channel requires a higher access tier".into(),
                })))
                .await;
        });
    }
    ws.max_message_size(channel::MAX_MESSAGE)
        .on_upgrade(move |socket| ws_session(socket, state.app, caller, local_gui, kind))
}

/// The realtime media plane (see realtime.rs). Any authenticated tier
/// may subscribe.
async fn rt_upgrade(
    State(state): State<HttpState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let ws = ws.protocols([WS_PROTOCOL]);
    let Ok(caller) = authenticate(&state, &headers, ws_protocol_token(&headers)) else {
        return websocket_unauthorized(ws);
    };
    ws.on_upgrade(move |socket| realtime::run(socket, caller.revoked))
}

/// One authenticated WebSocket carries one application channel. Independent
/// reader/writer futures keep output backpressure from blocking input or pongs.
async fn ws_session(
    socket: WebSocket,
    state: AppState,
    caller: Caller,
    local_gui: bool,
    kind: channel::Kind,
) {
    let Ok(mut endpoint) = channel::open(kind, state, caller, local_gui) else {
        return;
    };
    let (mut sink, mut stream) = socket.split();
    let reader = async {
        loop {
            match tokio::time::timeout(Duration::from_secs(10), stream.next()).await {
                Ok(Some(Ok(ws::Message::Binary(bytes)))) => {
                    if !matches!(
                        tokio::time::timeout(
                            Duration::from_secs(10),
                            endpoint.incoming.send(bytes.to_vec())
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        return;
                    }
                }
                Ok(Some(Ok(ws::Message::Ping(_) | ws::Message::Pong(_)))) => {}
                _ => return,
            }
        }
    };
    let writer = async {
        let mut ping = tokio::time::interval(Duration::from_secs(1));
        loop {
            let message = tokio::select! {
                out = endpoint.outgoing.recv() => match out {
                    Some(bytes) => ws::Message::Binary(bytes.into()),
                    None => { let _ = tokio::time::timeout(Duration::from_secs(10), sink.send(ws::Message::Close(None))).await; return; }
                },
                _ = ping.tick() => ws::Message::Ping(Vec::new().into()),
            };
            if !matches!(
                tokio::time::timeout(Duration::from_secs(10), sink.send(message)).await,
                Ok(Ok(()))
            ) {
                return;
            }
        }
    };
    tokio::select! { _ = reader => {}, _ = writer => {} }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(header::HeaderName, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(name, header::HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn ws_token_comes_from_the_offered_subprotocols() {
        let h = headers(&[(
            header::SEC_WEBSOCKET_PROTOCOL,
            "leafkvm, leafkvm.token.lk1_abc",
        )]);
        assert_eq!(ws_protocol_token(&h), Some("lk1_abc"));
        let h = headers(&[
            (header::SEC_WEBSOCKET_PROTOCOL, "leafkvm"),
            (header::SEC_WEBSOCKET_PROTOCOL, "leafkvm.token.lk1_abc"),
        ]);
        assert_eq!(ws_protocol_token(&h), Some("lk1_abc"));
        let h = headers(&[(header::SEC_WEBSOCKET_PROTOCOL, "leafkvm")]);
        assert_eq!(ws_protocol_token(&h), None);
    }

    #[test]
    fn download_token_comes_only_from_its_cookie() {
        let h = headers(&[(header::COOKIE, "a=1; leafkvm_dl=lk1_abc; b=2")]);
        assert_eq!(download_cookie_token(&h), Some("lk1_abc"));
        let h = headers(&[(header::COOKIE, "xleafkvm_dl=lk1_abc")]);
        assert_eq!(download_cookie_token(&h), None);
        assert_eq!(download_cookie_token(&HeaderMap::new()), None);
    }
}
