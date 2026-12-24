// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Transport-independent request handling. All three transports — HTTP
//! POST, WebSocket, WebRTC data channel — funnel every `Request` through
//! [`handle`], so authorization and dispatch live in exactly one place.

use std::sync::Arc;

use leafkvm_common::proto::{self, request::Req, ErrorCode as Code};

use crate::auth::Tier;
use crate::properties::{Bus, GetError, Registry, SetError};

#[derive(Clone)]
pub struct AppState {
    pub registry: Arc<Registry>,
    pub bus: Bus,
}

/// Who is asking: the privilege tier plus facts about the transport the
/// request arrived on. Built once per connection by the transport.
#[derive(Clone)]
pub struct Caller {
    pub tier: Tier,
    /// True only on the private (0600) local UNIX socket — the caller is
    /// a process on the device itself, e.g. the on-screen GUI. Orthogonal
    /// to the tier on purpose: locality is a transport fact, not a
    /// privilege level a token could carry.
    pub local: bool,
    /// The presented token in its stored form (lowercase hex SHA-256),
    /// which is what the token store keys on.
    pub token_sha256: Option<Arc<str>>,
    /// Cancelled when that token is revoked: whatever outlives the request
    /// that authenticated it ends then. Never cancelled for a caller
    /// without a token.
    pub revoked: tokio_util::sync::CancellationToken,
    /// Lifetime of the RPC channel, when this is a persistent connection.
    pub connection: Option<tokio_util::sync::CancellationToken>,
}

/// Handle one request from an authenticated client. Requests within a session
/// are handled in order.
pub async fn handle(
    state: &AppState,
    caller: &Caller,
    request: proto::Request,
    outgoing: Option<&tokio::sync::mpsc::Sender<Vec<u8>>>,
) -> proto::Response {
    let id = request.id;
    let Some(req) = request.req else {
        return error(id, Code::InvalidArgument, "empty request", String::new());
    };
    // The minimum tier is the arm's `(leafkvm.tier)` option in
    // proto.proto, which also holds the rationale per request.
    let required = Tier::from(req.tier());
    if !caller.tier.allows(required) {
        return error(
            id,
            Code::PermissionDenied,
            "permission denied",
            format!("requires {required} access, this token is {}", caller.tier),
        );
    }
    // Locality gate, on top of the tier: deciding a grant must stay a
    // physical-presence act — a remote full-tier token must not be able
    // to approve other tokens.
    if matches!(req, Req::ManualAuthDecision(_)) && !caller.local {
        return error(
            id,
            Code::PermissionDenied,
            "permission denied",
            "manual auth decisions are accepted only on the local control socket",
        );
    }

    match req {
        Req::SetProperty(property) => {
            let Some(prop) = property.prop else {
                return error(id, Code::InvalidArgument, "empty property", String::new());
            };
            match state.registry.set(prop) {
                Ok(()) => ok(id),
                Err(e @ (SetError::Unknown | SetError::ReadOnly)) => {
                    error(id, Code::InvalidArgument, &e.to_string(), String::new())
                }
                Err(SetError::Invalid(reason)) => {
                    error(id, Code::InvalidArgument, "invalid property value", reason)
                }
                Err(SetError::Failed(reason)) => {
                    error(id, Code::Unspecified, "property write failed", reason)
                }
            }
        }
        Req::RequestProperty(r) => {
            use proto::request_property::Property as Key;
            let number = match r.property {
                Some(Key::Number(number)) => number,
                Some(Key::Name(name)) => match proto::property::Prop::number_of(&name) {
                    Some(number) => number,
                    None => {
                        return error(id, Code::InvalidArgument, "unknown property", name);
                    }
                },
                None => return error(id, Code::InvalidArgument, "no property named", ""),
            };
            // Checked before fetching: a withheld property is never read.
            if let Some(required) = proto::property::Prop::tier_of(number).map(Tier::from) {
                if !caller.tier.allows(required) {
                    return error(
                        id,
                        Code::PermissionDenied,
                        "permission denied",
                        format!("requires {required} access, this token is {}", caller.tier),
                    );
                }
            }
            match state.registry.get(number).await {
                Ok(prop) => respond(
                    id,
                    proto::response::Resp::RequestProperty(proto::Property { prop: Some(prop) }),
                ),
                Err(GetError::Unknown) => error(
                    id,
                    Code::InvalidArgument,
                    "unknown property",
                    format!("no property number {number}"),
                ),
                Err(GetError::NotImplemented) => error(
                    id,
                    Code::NotImplemented,
                    "property not implemented",
                    proto::property::Prop::name_of(number).unwrap_or_default(),
                ),
                Err(GetError::Unavailable) => error(
                    id,
                    Code::Busy,
                    "property value not available",
                    proto::property::Prop::name_of(number).unwrap_or_default(),
                ),
            }
        }
        Req::RequestScreenshot(r) => {
            if r.quality > 99 {
                return error(
                    id,
                    Code::InvalidArgument,
                    "invalid quality",
                    "quality must be 0 (default) or 1..=99",
                );
            }
            let quality = (r.quality != 0).then_some(r.quality as u8);
            // Answered inline: the capture bounds itself (~1.5 s, plus the
            // CPU encode for PNG), and this session's other traffic waits
            // behind it meanwhile. Oversized responses are the transport's
            // problem — the WebRTC bridge fragments them (see webrtc.rs).
            let image = match r.format() {
                proto::ScreenshotFormat::Jpeg => {
                    crate::media::video::screenshot_jpeg(quality).await
                }
                proto::ScreenshotFormat::Png => crate::media::video::screenshot_png().await,
            };
            match image {
                Ok(image) => respond(
                    id,
                    proto::response::Resp::RequestScreenshot(proto::RequestScreenshotResponse {
                        image,
                    }),
                ),
                Err(e) => failed(id, "screenshot failed", &e),
            }
        }
        // Answered inline, like request_screenshot.
        Req::OcrSnapshot(r) => {
            if r.quality > 99 {
                return error(
                    id,
                    Code::InvalidArgument,
                    "invalid quality",
                    "quality must be 0 (default) or 1..=99",
                );
            }
            let quality = (r.quality != 0).then_some(r.quality as u8);
            match crate::media::video::ocr_snapshot(quality).await {
                Ok(snapshot) => respond(id, proto::response::Resp::OcrSnapshot(snapshot)),
                Err(e) => ocr_failed(id, "snapshot failed", e),
            }
        }
        Req::OcrSnapshotImage(r) => match crate::media::video::ocr_snapshot_image(&r.snapshot_id) {
            Ok(jpeg) => respond(
                id,
                proto::response::Resp::OcrSnapshotImage(proto::OcrSnapshotImageResponse { jpeg }),
            ),
            Err(e) => ocr_failed(id, "snapshot image failed", e),
        },
        // The ack means the install started; progress reaches every client
        // through the ocr_install_state property.
        Req::StartOcrInstall(r) => {
            match crate::media::video::start_ocr_install(&r.base_url).await {
                Ok(()) => ok(id),
                Err(e) => ocr_failed(id, "failed to start the OCR model install", e),
            }
        }
        Req::CancelOcrInstall(_) => {
            crate::media::video::cancel_ocr_install().await;
            ok(id)
        }
        Req::RemoveOcrModels(_) => match crate::media::video::remove_ocr_models().await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to remove the OCR models", &e),
        },
        // Answered inline: a region takes up to about a second, plus loading
        // the models when they were unloaded.
        Req::Ocr(r) => match crate::media::video::ocr(r).await {
            Ok(result) => respond(id, proto::response::Resp::Ocr(result)),
            Err(e) => ocr_failed(id, "text recognition failed", e),
        },
        // Answered inline, like request_screenshot: this session waits
        // for the GUI's file (see gui::screenshot).
        Req::RequestGuiScreenshot(_) => match crate::gui::screenshot().await {
            Ok(image) => respond(
                id,
                proto::response::Resp::RequestGuiScreenshot(proto::RequestGuiScreenshotResponse {
                    image,
                }),
            ),
            Err(crate::gui::ScreenshotError::NoGui) => error(
                id,
                Code::Busy,
                "no GUI connected",
                "the on-device GUI session is not connected",
            ),
            Err(crate::gui::ScreenshotError::Failed(e)) => failed(id, "GUI screenshot failed", &e),
        },
        Req::ManualAuthDecision(r) => {
            let decision = if r.approve {
                // The screen names the tier it grants; approving without
                // one has no fallback to reach for.
                match r.tier.parse() {
                    Ok(tier) => crate::auth::manual_auth::Decision::Approved(tier),
                    Err(_) => {
                        return error(
                            id,
                            Code::InvalidArgument,
                            "unknown tier",
                            format!("approve must name the granted tier, got {:?}", r.tier),
                        );
                    }
                }
            } else {
                crate::auth::manual_auth::Decision::Rejected
            };
            match crate::auth::manual_auth::decide(r.request_id, decision) {
                Ok(()) => ok(id),
                Err(()) => error(
                    id,
                    Code::InvalidArgument,
                    "no such pending manual auth request",
                    "already decided, or its client stopped waiting",
                ),
            }
        }
        // Success answers plain ok; the new per-tier state reaches every
        // client as the auth_passwords_state property.
        Req::SetAuthPassword(r) => {
            let Ok(tier) = r.tier.parse::<Tier>() else {
                return error(
                    id,
                    Code::InvalidArgument,
                    "unknown tier",
                    format!("no tier named {:?}", r.tier),
                );
            };
            match r.password {
                None => match crate::auth::delete_password(tier) {
                    Ok(()) => ok(id),
                    Err(e) => error(id, Code::InvalidArgument, "password not removed", e.0),
                },
                Some(password) if password.is_empty() => error(
                    id,
                    Code::InvalidArgument,
                    "empty password",
                    "removing a password is done by leaving it unset",
                ),
                // bcrypt hashing is ~100 ms by design; keep it off the
                // async workers.
                Some(password) => {
                    let hashed = tokio::task::spawn_blocking(move || {
                        crate::auth::set_password(tier, &password)
                    })
                    .await;
                    match hashed {
                        Ok(Ok(Ok(()))) => ok(id),
                        Ok(Ok(Err(e))) => error(id, Code::InvalidArgument, "password not set", e.0),
                        Ok(Err(e)) => failed(id, "failed to set the password", &e),
                        Err(e) => error(
                            id,
                            Code::Unspecified,
                            "failed to set the password",
                            e.to_string(),
                        ),
                    }
                }
            }
        }
        // Sign-out: drop the caller's own token from the store. A caller
        // with no token has nothing to revoke — the local control socket
        // is authorized by its file mode, not by anything logout could
        // take away.
        Req::Logout(_) => match &caller.token_sha256 {
            Some(hash) if crate::auth::revoke(hash) => ok(id),
            Some(_) => error(
                id,
                Code::InvalidArgument,
                "no such token",
                "this token was already revoked",
            ),
            None => error(
                id,
                Code::InvalidArgument,
                "nothing to log out of",
                "this connection presented no access token",
            ),
        },
        // Stores the pair only; the client switches tls_config to CUSTOM
        // separately, which is what makes the HTTPS listener pick it up.
        Req::SetTlsCertificate(r) => {
            match crate::config::tls_files::set(&r.certificate, &r.private_key) {
                Ok(()) => ok(id),
                Err(e) => failed(id, "failed to store the certificate", &e),
            }
        }
        Req::SetVideoSocket(r) => match crate::media::video::set_preview_socket(r.path) {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to set video socket", &e),
        },
        Req::RunMacro(r) => {
            match crate::input::run_macro(
                &state.bus,
                r,
                caller.connection.as_ref(),
                outgoing.cloned(),
            )
            .await
            {
                // Playback progress reaches every client as
                // Event.macro_event, keyed by this id.
                Ok(response) => respond(id, proto::response::Resp::RunMacro(response)),
                Err(reason) => error(id, Code::Unspecified, "cannot run macro", reason),
            }
        }
        Req::PauseMacro(_) => {
            crate::input::set_macro_paused(true);
            ok(id)
        }
        Req::ResumeMacro(_) => {
            crate::input::set_macro_paused(false);
            ok(id)
        }
        Req::CancelMacro(_) => {
            crate::input::cancel_macro();
            ok(id)
        }
        Req::GetTimezoneList(_) => respond(
            id,
            proto::response::Resp::GetTimezoneList(proto::TimezoneList {
                zones: crate::sys::tz::list().to_vec(),
            }),
        ),
        Req::ListFiles(r) => {
            // Listing sniffs disk images and performs synchronous filesystem
            // reads. Keep it off the workers serving capture/encoder readiness.
            match tokio::task::spawn_blocking(move || crate::files::list(&r.path)).await {
                Ok(Ok(resp)) => respond(id, proto::response::Resp::ListFiles(resp)),
                Ok(Err(e)) => file_error(id, e),
                Err(e) => error(id, Code::Unspecified, "failed to list files", e.to_string()),
            }
        }
        Req::ReadFile(r) => match crate::files::read_range(&r.path, r.offset, r.length) {
            Ok(resp) => respond(id, proto::response::Resp::ReadFile(resp)),
            Err(e) => file_error(id, e),
        },
        Req::CreateDiskImage(r) => match crate::storage::create_disk_image(&r.path, r.size) {
            Ok(()) => ok(id),
            Err(e) => file_error(id, e),
        },
        Req::RenameFile(r) => match crate::files::rename(&r.from, &r.to, r.overwrite) {
            Ok(()) => ok(id),
            Err(e) => file_error(id, e),
        },
        Req::DeleteFile(r) => match crate::files::delete(&r.path, r.recursive, r.partial_upload) {
            Ok(()) => ok(id),
            Err(e) => file_error(id, e),
        },
        Req::BeginFileUpload(r) => {
            match crate::files::upload::begin(&r.path, r.size, r.overwrite) {
                Ok(resp) => respond(id, proto::response::Resp::BeginFileUpload(resp)),
                Err(e) => file_error(id, e),
            }
        }
        Req::UploadFileChunk(r) => {
            match crate::files::upload::chunk(&r.upload_id, r.offset, &r.data) {
                Ok(resp) => respond(id, proto::response::Resp::UploadFileChunk(resp)),
                Err(e) => file_error(id, e),
            }
        }
        // The ack means the download started; progress reaches every
        // realtime client via the url_download_state property.
        Req::StartUrlDownload(r) => match crate::files::url_download::start(r).await {
            Ok(()) => ok(id),
            Err(e) => file_error(id, e),
        },
        Req::CancelUrlDownload(r) => {
            match crate::files::url_download::cancel(r.keep_partial).await {
                Ok(()) => ok(id),
                Err(e) => file_error(id, e),
            }
        }
        // The ack races the reboot itself; clients treat the connection
        // dropping as the real signal.
        Req::Reboot(r) => match crate::sys::power::reboot(r.mode()).await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to reboot", &e),
        },
        Req::FactoryReset(_) => match crate::sys::power::factory_reset().await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to start the factory reset", &e),
        },
        // The ack means the scan started; progress and results reach every
        // realtime client via the wlan_scan_state property.
        Req::ScanWlan(_) => match crate::net::wlan::scan().await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to start wlan scan", &e),
        },
        Req::ConnectWlan(r) => match crate::net::wlan::connect(r).await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to connect", &e),
        },
        Req::DisconnectWlan(r) => match crate::net::wlan::disconnect(r.ssid).await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to disconnect", &e),
        },
        Req::ForgetWlan(r) => match crate::net::wlan::forget(r.ssid).await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to forget network", &e),
        },
        // Bare ack; the refreshed lease reaches every realtime client as
        // an ethernet_state property_update.
        Req::RenewDhcpLease(_) => match crate::net::renew_dhcp_lease().await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to renew the DHCP lease", &e),
        },
        Req::SendWolPacket(r) => match crate::net::wol::send_magic_packet(&r.mac_address).await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to send WOL packet", &e),
        },
        Req::MountHttpMedia(r) => acked(
            id,
            "failed to mount HTTP media",
            crate::storage::mount_http(r).await,
        ),
        Req::MountStorageMedia(r) => acked(
            id,
            "failed to mount storage media",
            crate::storage::mount_storage(r).await,
        ),
        Req::EjectMedia(r) => acked(id, "failed to eject media", crate::storage::eject(r).await),
        Req::InsertMedia(_) => acked(id, "failed to insert media", crate::storage::insert().await),
        Req::ClearHttpMediaHistory(_) => {
            crate::storage::clear_http_history();
            ok(id)
        }
        Req::ProbeMirrors(r) => match crate::storage::start_probe(&state.bus, r) {
            // Results reach every client as Event.mirror_probe_event,
            // keyed by this id.
            Ok(probe_id) => respond(
                id,
                proto::response::Resp::ProbeMirrors(proto::ProbeMirrorsResponse { probe_id }),
            ),
            Err(reason) => error(id, Code::InvalidArgument, "cannot probe mirrors", reason),
        },
        Req::ReconnectUsb(_) => match crate::usb::manager().await.reconnect().await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to reconnect USB", &e),
        },
        // The ack means the update started; progress reaches every
        // realtime client via the ota_state property.
        Req::StartOta(r) => match crate::ota::start(r).await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to start the OTA update", &e),
        },
        // Also the "reset a failed/unwanted update" action; reverts a
        // pending A/B flip.
        Req::CancelOta(_) => match crate::ota::cancel().await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to cancel the OTA update", &e),
        },
        // The ack means the check is queued; the result reaches every
        // realtime client via the ota_update_check_state property.
        Req::CheckOtaUpdates(r) => {
            crate::ota::start_check(r.show_all);
            ok(id)
        }
        Req::SignNonce(r) => {
            let Ok(nonce) = <[u8; 32]>::try_from(r.nonce.as_slice()) else {
                return error(
                    id,
                    Code::InvalidArgument,
                    "invalid nonce",
                    "the nonce must be exactly 32 bytes",
                );
            };
            match crate::prod::sign_nonce(nonce) {
                Ok(encrypted) => respond(
                    id,
                    proto::response::Resp::SignNonce(proto::SignNonceResponse {
                        encrypted_nonce: encrypted.to_vec(),
                    }),
                ),
                Err(e) => failed(id, "failed to sign the nonce", &e),
            }
        }
        // The ack means the install started; progress reaches every
        // realtime client via the vpn_install_state property.
        Req::StartTailscaleInstall(r) => match crate::vpn::start_install(r).await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to start the Tailscale install", &e),
        },
        Req::CancelVpnInstall(_) => match crate::vpn::cancel_install().await {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to cancel the install", &e),
        },
        // Output and exit reach every client as
        // Event.tailscale_command_event, keyed by this pid.
        Req::RunTailscaleCommand(r) => match crate::vpn::run_command(r, &state.bus).await {
            Ok(pid) => respond(
                id,
                proto::response::Resp::RunTailscaleCommand(proto::RunTailscaleCommandResponse {
                    pid,
                }),
            ),
            Err(e) => failed(id, "failed to run the tailscale command", &e),
        },
        // Like run_tailscale_command, with the command chosen here.
        Req::TailscaleLogin(r) => match crate::vpn::login(r, &state.bus).await {
            Ok(Ok(pid)) => respond(
                id,
                proto::response::Resp::TailscaleLogin(proto::RunTailscaleCommandResponse { pid }),
            ),
            Ok(Err(e)) => error(
                id,
                Code::InvalidArgument,
                "invalid login server",
                e.to_string(),
            ),
            Err(e) => failed(id, "failed to log in to Tailscale", &e),
        },
        Req::TerminateTailscaleCommand(r) => match crate::vpn::terminate(r.pid) {
            Ok(()) => ok(id),
            Err(e) => failed(id, "failed to terminate the tailscale command", &e),
        },
        _ => error(
            id,
            Code::NotImplemented,
            "not implemented yet",
            String::new(),
        ),
    }
}

fn ok(id: u32) -> proto::Response {
    proto::Response { id, resp: None }
}

fn respond(id: u32, resp: proto::response::Resp) -> proto::Response {
    proto::Response {
        id,
        resp: Some(resp),
    }
}

fn file_error(id: u32, e: crate::files::Error) -> proto::Response {
    error(id, Code::Unspecified, &e.message, e.detail)
}

fn error(id: u32, code: Code, message: &str, detail: impl Into<String>) -> proto::Response {
    fail(id, crate::error::new(code, message, detail))
}

fn ocr_failed(id: u32, message: &str, e: crate::media::video::OcrError) -> proto::Response {
    use crate::media::video::OcrError;
    match e {
        OcrError::Invalid(reason) => {
            error(id, Code::InvalidArgument, "invalid OCR request", reason)
        }
        OcrError::NotInstalled(detail) => error(
            id,
            Code::NotInstalled,
            "text recognition is not installed",
            detail,
        ),
        OcrError::Installing => error(
            id,
            Code::Installing,
            "text recognition is being installed",
            String::new(),
        ),
        OcrError::Busy(detail) => error(id, Code::Busy, message, detail),
        OcrError::Failed(e) => failed(id, message, &e),
    }
}

fn failed(id: u32, message: &str, e: &color_eyre::Report) -> proto::Response {
    fail(id, crate::error::report(message, e))
}

fn fail(id: u32, error: proto::Error) -> proto::Response {
    proto::Response {
        id,
        resp: Some(proto::response::Resp::Error(error)),
    }
}

fn acked(id: u32, message: &str, result: color_eyre::Result<()>) -> proto::Response {
    match result {
        Ok(()) => ok(id),
        Err(e) => failed(id, message, &e),
    }
}
