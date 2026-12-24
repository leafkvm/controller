// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The GUI's connection to leafkvm-server: one persistent
//! ProtoBuf-over-WebSocket session on the server's private control socket,
//! plus typed wrappers for every request the GUI makes.
//!
//! The GUI connects to `/api/ws?local=1` — the `local=1` claim is only
//! accepted on the 0600 UNIX socket and marks this session as the
//! on-screen GUI, which is what routes manual-auth dialog events here.
//! On connect the server pushes every property as a `property_update`
//! burst and then pushes changes; the GUI never polls, it reduces over
//! [`Handler::property_update`]. On any error the connection is retried
//! every second; reconnecting replays the burst, so it is also a full
//! resynchronization.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use color_eyre::eyre::{self, eyre};
use futures_util::{SinkExt as _, StreamExt as _};
use leafkvm_common::proto::{self, request::Req, response::Resp};
use log::{debug, error, info, warn};
use prost::Message as _;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::WebSocketStream;

/// Matches the server's `--control-socket` default.
pub const DEFAULT_CONTROL_SOCKET: &str = "/run/leafkvm/control.sock";

/// UI-side sink for everything the server sends on its own. Called on the
/// connection task, never on the slint event loop — implementations hop
/// with `slint::invoke_from_event_loop`.
pub trait Handler: Send + Sync + 'static {
    /// A fresh connection is up; the property burst is about to arrive.
    /// Re-push connection-scoped state the server forgot (video socket)
    /// and re-request the on-demand properties here.
    fn connected(&self);
    /// An established connection died. Everything previously reduced from
    /// it is now stale — the server may restart with different state, and
    /// the burst on reconnect only replays properties, not events.
    /// Not called for failed connection attempts, so a down server logs
    /// one of these per drop, not one per retry.
    fn disconnected(&self);
    /// The first reply on each connection follows the complete initial burst.
    fn initial_state_received(&self) {}
    fn property_update(&self, prop: proto::property::Prop);
    fn event(&self, event: proto::event::Event);
}

struct Command {
    req: Req,
    respond: oneshot::Sender<proto::Response>,
}

static CMD_TX: OnceLock<mpsc::UnboundedSender<Command>> = OnceLock::new();
static CONNECTED: AtomicBool = AtomicBool::new(false);

/// Spawns the connection task. Call once, before any request.
pub fn start(socket: PathBuf, handler: impl Handler) {
    let (tx, rx) = mpsc::unbounded_channel();
    assert!(CMD_TX.set(tx).is_ok(), "api::start called twice");
    tokio::spawn(run(socket, rx, handler));
}

pub fn is_connected() -> bool {
    CONNECTED.load(Ordering::Relaxed)
}

async fn run(
    socket: PathBuf,
    mut commands: mpsc::UnboundedReceiver<Command>,
    handler: impl Handler,
) {
    let mut last_error = String::new();
    loop {
        match connect(&socket).await {
            Ok(ws) => {
                info!("connected to server at {}", socket.display());
                last_error.clear();
                CONNECTED.store(true, Ordering::Relaxed);
                handler.connected();
                connection(ws, &mut commands, &handler).await;
                CONNECTED.store(false, Ordering::Relaxed);
                handler.disconnected();
                warn!("server connection lost, reconnecting");
            }
            Err(e) => {
                // The server being down is normal at boot; complain once
                // per distinct failure, not once per second.
                let msg = format!("{e:#}");
                if msg != last_error {
                    warn!("cannot reach server at {}: {msg}", socket.display());
                    last_error = msg;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn connect(socket: &PathBuf) -> eyre::Result<WebSocketStream<UnixStream>> {
    let stream = UnixStream::connect(socket).await?;
    // The host part of the URI is meaningless over a UNIX socket but
    // required by the WebSocket handshake.
    let (ws, _response) =
        tokio_tungstenite::client_async("ws://localhost/api/ws?local=1", stream).await?;
    Ok(ws)
}

/// Runs one established session until the socket dies. Requests still
/// pending on exit fail by drop: their oneshot senders vanish and the
/// waiters in [`request`] see the channel close.
async fn connection(
    ws: WebSocketStream<UnixStream>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    handler: &impl Handler,
) {
    let (mut sink, mut stream) = ws.split();
    let mut pending: HashMap<u32, oneshot::Sender<proto::Response>> = HashMap::new();
    // Per-connection, starting at 1, as proto.proto specifies.
    let mut next_id: u32 = 1;
    let mut initial_state_received = false;

    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { return };
                let id = next_id;
                next_id += 1;
                let frame = proto::ClientMessage {
                    msg: Some(proto::client_message::Msg::Request(proto::Request {
                        id,
                        req: Some(command.req),
                    })),
                }
                .encode_to_vec();
                pending.insert(id, command.respond);
                if sink.send(tungstenite::Message::binary(frame)).await.is_err() {
                    return;
                }
            }
            msg = stream.next() => match msg {
                Some(Ok(tungstenite::Message::Binary(bytes))) => {
                    match proto::ServerMessage::decode(bytes.as_ref()) {
                        Ok(msg) => {
                            if matches!(msg.msg, Some(proto::server_message::Msg::Response(_)))
                                && !initial_state_received
                            {
                                initial_state_received = true;
                                handler.initial_state_received();
                            }
                            dispatch(msg, &mut pending, handler);
                        }
                        Err(e) => warn!("dropping undecodable server message: {e}"),
                    }
                }
                // tungstenite answers pings internally.
                Some(Ok(tungstenite::Message::Close(_))) | None => return,
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    debug!("websocket error: {e}");
                    return;
                }
            },
        }
    }
}

fn dispatch(
    msg: proto::ServerMessage,
    pending: &mut HashMap<u32, oneshot::Sender<proto::Response>>,
    handler: &impl Handler,
) {
    match msg.msg {
        Some(proto::server_message::Msg::Response(response)) => {
            // A property read answers with the value; it reduces like a
            // push.
            if let Some(Resp::RequestProperty(proto::Property { prop: Some(prop) })) =
                &response.resp
            {
                handler.property_update(prop.clone());
            }
            match pending.remove(&response.id) {
                // Err = the requester stopped waiting; fine.
                Some(respond) => drop(respond.send(response)),
                None => warn!("response for unknown request id {}", response.id),
            }
        }
        Some(proto::server_message::Msg::PropertyUpdate(property)) => {
            if let Some(prop) = property.prop {
                handler.property_update(prop);
            }
        }
        Some(proto::server_message::Msg::Event(event)) => {
            if let Some(event) = event.event {
                handler.event(event);
            }
        }
        None => {}
    }
}

// ---- Requests --------------------------------------------------------------

/// One request, one response. `Ok(None)` is the bare success ack; a
/// server-side `Error` response comes back as `Err`, as does losing the
/// connection while waiting.
pub async fn request(req: Req) -> eyre::Result<Option<Resp>> {
    let (respond, rx) = oneshot::channel();
    CMD_TX
        .get()
        .ok_or_else(|| eyre!("api::start not called"))?
        .send(Command { req, respond })
        .map_err(|_| eyre!("api connection task gone"))?;
    let response = rx.await.map_err(|_| eyre!("server connection lost"))?;
    match response.resp {
        Some(Resp::Error(e)) => {
            let text = if e.detail.is_empty() {
                e.message.clone()
            } else {
                format!("{}: {}", e.message, e.detail)
            };
            if e.code() == proto::ErrorCode::InvalidArgument {
                Err(InvalidArgument(text).into())
            } else {
                Err(eyre!("{text}"))
            }
        }
        resp => Ok(resp),
    }
}

/// The server refused a request as malformed (ERROR_CODE_INVALID_ARGUMENT):
/// found with `downcast_ref` on an error from [`request`].
#[derive(Debug)]
pub struct InvalidArgument(pub String);

impl std::fmt::Display for InvalidArgument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidArgument {}

/// Fire-and-forget request: the only interesting outcome is failure,
/// which is logged. Most of the server surface is still being ported —
/// "not implemented yet" errors from it land here.
pub(crate) fn act(label: &'static str, req: Req) {
    tokio::spawn(async move {
        if let Err(e) = request(req).await {
            error!("{label}: {e}");
        }
    });
}

// ---- Typed wrappers --------------------------------------------------------

/// Write one property (whole-message replace). Success is a bare ack; the
/// new value comes back as a property_update broadcast.
pub fn set_property(prop: proto::property::Prop) {
    act(
        "set_property",
        Req::SetProperty(proto::Property { prop: Some(prop) }),
    );
}

/// Like [`set_property`], but reports the outcome — for the few writes
/// whose result the UI shows (or acts on) instead of just logging.
pub async fn set_property_wait(prop: proto::property::Prop) -> eyre::Result<()> {
    request(Req::SetProperty(proto::Property { prop: Some(prop) }))
        .await
        .map(|_| ())
}

/// Read one property (by example value — only the variant matters; its
/// field number is what goes on the wire). The value arrives through
/// [`Handler::property_update`], like a push. Background polling, so a
/// failure — a property this server does not implement yet, a daemon that
/// did not answer — is only debug-logged.
pub fn request_property(prop: proto::property::Prop) {
    let number = prop.number();
    tokio::spawn(async move {
        let req = Req::RequestProperty(proto::RequestProperty {
            property: Some(proto::request_property::Property::Number(number)),
        });
        if let Err(e) = request(req).await {
            debug!("request_property {number}: {e}");
        }
    });
}

/// Busy is routine here (another scan or an association in flight) and
/// the next periodic scan retries, so a failure is only debug-logged.
pub fn scan_wlan() {
    tokio::spawn(async {
        if let Err(e) = request(Req::ScanWlan(proto::WlanScanRequest {})).await {
            debug!("scan_wlan: {e}");
        }
    });
}

/// Ok only means the attempt started; its outcome arrives as wpa events.
pub async fn connect_wlan(
    ssid: String,
    username: Option<String>,
    psk: Option<String>,
) -> eyre::Result<()> {
    request(Req::ConnectWlan(proto::ConnectWlanRequest {
        ssid,
        username,
        psk,
    }))
    .await
    .map(|_| ())
}

pub fn forget_wlan(ssid: String) {
    act(
        "forget_wlan",
        Req::ForgetWlan(proto::ForgetWlanRequest { ssid }),
    );
}

pub fn rustdesk_cm_action(conn_id: i32, approve: bool) {
    act(
        "rustdesk_cm_action",
        Req::RustdeskCmAction(proto::RustdeskCmActionRequest { conn_id, approve }),
    );
}

/// Verdict on a pending manual token grant. Only ever valid from this
/// session — the server accepts it solely over the control socket.
pub fn manual_auth_decision(request_id: u32, approve: bool, tier: String) {
    act(
        "manual_auth_decision",
        Req::ManualAuthDecision(proto::ManualAuthDecisionRequest {
            request_id,
            approve,
            tier,
        }),
    );
}

/// Sets (`Some`) or removes (`None`) a tier's login password. Hashing
/// takes the device a moment. Returns once the state after it has reached
/// [`Handler::property_update`]: the broadcast may come after the ack, so
/// it is read back.
pub async fn set_auth_password(tier: String, password: Option<String>) {
    let req = Req::SetAuthPassword(proto::SetAuthPasswordRequest { tier, password });
    if let Err(e) = request(req).await {
        error!("set_auth_password: {e}");
    }
    for prop in [
        proto::property::Prop::AuthPasswordsState(Default::default()),
        proto::property::Prop::AuthLoginState(Default::default()),
    ] {
        let req = Req::RequestProperty(proto::RequestProperty {
            property: Some(proto::request_property::Property::Number(prop.number())),
        });
        if let Err(e) = request(req).await {
            warn!("set_auth_password: reading the state back: {e}");
        }
    }
}

/// Points the preview pipeline at our video socket; `None` disables the
/// preview output.
pub fn set_video_socket(path: Option<String>) {
    act(
        "set_video_socket",
        Req::SetVideoSocket(proto::SetVideoSocketRequest { path }),
    );
}

pub fn set_tailscale_enabled(enabled: bool) {
    set_property(proto::property::Prop::TailscaleEnabled(
        proto::TailscaleEnabled { enabled },
    ));
}

pub async fn start_tailscale_install(source: proto::TailscaleDownloadSource) -> eyre::Result<()> {
    request(Req::StartTailscaleInstall(
        proto::StartTailscaleInstallRequest {
            source: Some(proto::start_tailscale_install_request::Source::Latest(
                source as i32,
            )),
        },
    ))
    .await
    .map(|_| ())
}

pub fn cancel_vpn_install() {
    act(
        "cancel_vpn_install",
        Req::CancelVpnInstall(proto::CancelVpnInstallRequest {}),
    );
}

pub async fn run_tailscale_command(args: Vec<String>) -> eyre::Result<u32> {
    match request(Req::RunTailscaleCommand(
        proto::RunTailscaleCommandRequest { args },
    ))
    .await?
    {
        Some(Resp::RunTailscaleCommand(resp)) => Ok(resp.pid),
        other => Err(eyre::eyre!(
            "unexpected run_tailscale_command response: {other:?}"
        )),
    }
}

/// Log in to Tailscale: `login_server` None for its own server, else an
/// alternative one as typed. Answers with the pid of the command it runs.
pub async fn tailscale_login(login_server: Option<String>) -> eyre::Result<u32> {
    match request(Req::TailscaleLogin(proto::TailscaleLoginRequest {
        login_server,
    }))
    .await?
    {
        Some(Resp::TailscaleLogin(resp)) => Ok(resp.pid),
        other => Err(eyre::eyre!(
            "unexpected tailscale_login response: {other:?}"
        )),
    }
}

pub fn terminate_tailscale_command(pid: u32) {
    act(
        "terminate_tailscale_command",
        Req::TerminateTailscaleCommand(proto::TerminateTailscaleCommandRequest { pid }),
    );
}
