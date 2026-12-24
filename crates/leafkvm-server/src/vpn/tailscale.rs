// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Tailscale: picking the right tarball, reading the daemon's status, and
//! running the `tailscale` CLI on the client's behalf.
//!
//! The device ships without Tailscale; [`super::start_install`] puts it in
//! `/userdata/tailscale/bin` where the (pre-installed) `tailscaled.service`
//! unit expects it. Everything here therefore has to cope with the binary,
//! the unit and the socket all being absent.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use color_eyre::eyre::{self, bail, eyre, WrapErr as _};
use futures_util::future::BoxFuture;
use leafkvm_common::proto::{self, property::Prop};
use serde::Deserialize;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tracing::warn;

use crate::properties::{Bus, PropertySource, SetError};
use crate::sys::dbus;
use crate::vpn::installer::{self, InstallConfig};
use crate::vpn::login_server::{self, Carried, InvalidLoginServer};

const DIR: &str = "/userdata/tailscale";
const BIN: &str = "/userdata/tailscale/bin/tailscale";
const DAEMON_BIN: &str = "/userdata/tailscale/bin/tailscaled";
const SERVICE: &str = "tailscaled.service";
const STABLE_URL: &str = "https://pkgs.tailscale.com/stable/";
const LOCALAPI_SOCKET: &str = "/run/tailscale/tailscaled.sock";
/// Presence keeps tailscaled from running: the unit conditions on its
/// absence. `create-userdata-dirs.service` makes the parent directory at
/// boot, so it is always there to be watched and written.
pub const DISABLE_FILE: &str = "/userdata/tailscale/disable";

// ---- Enable / disable ------------------------------------------------------

/// Read the disable marker. Free function so `properties::file_watch` can share it.
pub fn enabled_prop() -> Prop {
    Prop::TailscaleEnabled(proto::TailscaleEnabled {
        enabled: !Path::new(DISABLE_FILE).exists(),
    })
}

pub struct EnabledSource;

impl PropertySource for EnabledSource {
    fn number(&self) -> u32 {
        Prop::TailscaleEnabled(Default::default()).number()
    }

    fn current(&self) -> Option<Prop> {
        Some(enabled_prop())
    }

    fn set(&self, value: Prop) -> Result<(), SetError> {
        let Prop::TailscaleEnabled(value) = value else {
            return Err(SetError::Invalid(
                "property value has the wrong type".to_string(),
            ));
        };
        // Marker first: it is what survives a reboot, so it is the part
        // whose failure the client hears about. Writing it is also what
        // pushes the new value out, via the `properties::file_watch` watch.
        set_marker(value.enabled)?;
        sync_service(value.enabled);
        Ok(())
    }
}

fn set_marker(enabled: bool) -> Result<(), SetError> {
    let failed = |what: &str, e: std::io::Error| {
        SetError::Failed(format!("failed to {what} {DISABLE_FILE}: {e}"))
    };
    if enabled {
        match std::fs::remove_file(DISABLE_FILE) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(failed("remove", e)),
        }
    } else {
        std::fs::write(DISABLE_FILE, b"disabled\n").map_err(|e| failed("write", e))?;
        std::fs::File::open(DISABLE_FILE)
            .and_then(|f| f.sync_all())
            .map_err(|e| failed("sync", e))
    }
}

/// Make the marker take effect now rather than at the next boot.
/// Detached and log-only: the durable state is already committed.
///
/// Enabling on a device with no Tailscale installed is not an error — the
/// unit's other condition (the binary existing) simply keeps it stopped,
/// and it will come up on its own once the installer lands the binaries.
fn sync_service(enabled: bool) {
    tokio::spawn(async move {
        let res = if enabled {
            // A unit that hit its restart-rate limit refuses to start
            // until its failed state is cleared.
            if let Err(e) = dbus::reset_failed_service(SERVICE).await {
                warn!("failed to reset {SERVICE}: {e:#}");
            }
            dbus::start_service(SERVICE).await
        } else {
            dbus::stop_service(SERVICE).await
        };
        if let Err(e) = res {
            warn!("failed to update {SERVICE}: {e:#}");
        }
    });
}

// ---- Install ---------------------------------------------------------------

/// `Tarballs` maps a Go arch name to the file under [`STABLE_URL`].
#[derive(Deserialize)]
struct StableIndex {
    #[serde(rename = "Tarballs")]
    tarballs: HashMap<String, String>,
    #[serde(rename = "TarballsVersion")]
    tarballs_version: String,
}

/// Rust's `target_arch` spelling -> Go's, which is what Tailscale's index
/// is keyed by.
fn go_arch(arch: &str) -> Option<&'static str> {
    Some(match arch {
        "x86" => "386",
        "x86_64" => "amd64",
        "arm" => "arm",
        "aarch64" => "arm64",
        "mips" => "mips",
        "mips64" | "mips64r6" => "mips64",
        "mips64el" | "mips64r6el" => "mips64le",
        "mipsel" => "mipsle",
        "riscv64" => "riscv64",
        _ => return None,
    })
}

/// The latest stable tarball's path relative to the Tailscale package
/// root, and its version string. The download source is chosen separately.
async fn latest_tarball_path() -> eyre::Result<(String, String)> {
    let arch = std::env::consts::ARCH;
    let go_arch =
        go_arch(arch).ok_or_else(|| eyre!("no Tailscale build for this architecture: {arch}"))?;

    let response = reqwest::Client::new()
        .get(format!("{STABLE_URL}?mode=json&os=linux"))
        .send()
        .await
        .wrap_err("failed to fetch the Tailscale stable index")?;
    if !response.status().is_success() {
        bail!(
            "failed to fetch the Tailscale stable index: HTTP {}",
            response.status()
        );
    }
    let index: StableIndex = response
        .json()
        .await
        .wrap_err("failed to parse the Tailscale stable index")?;

    let file = index
        .tarballs
        .get(go_arch)
        .ok_or_else(|| eyre!("the Tailscale stable index has no {go_arch} ({arch}) build"))?;
    Ok((format!("stable/{file}"), index.tarballs_version))
}

pub async fn start_install(req: proto::StartTailscaleInstallRequest) -> eyre::Result<()> {
    use proto::start_tailscale_install_request::Source;

    let (download_url, version) = match req.source {
        Some(Source::Latest(source)) => {
            let source = proto::TailscaleDownloadSource::try_from(source)
                .wrap_err("unknown Tailscale download source")?;
            let (path, version) = latest_tarball_path().await?;
            let url = match source {
                proto::TailscaleDownloadSource::Official => {
                    format!("https://pkgs.tailscale.com/{path}")
                }
                proto::TailscaleDownloadSource::LeafkvmCdn => {
                    crate::prod::tailscale_download_url(path).await?
                }
            };
            (url, Some(version))
        }
        Some(Source::CustomUrl(url)) => {
            if url.trim().is_empty() {
                bail!("a custom Tailscale package URL must not be empty");
            }
            (url, None)
        }
        None => {
            bail!("a Tailscale install source is required");
        }
    };

    installer::start(InstallConfig {
        display_name: "Tailscale",
        download_url,
        version,
        install_dir: format!("{DIR}/bin").into(),
        work_dir: DIR.into(),
        expected_files: &["tailscale", "tailscaled"],
        service: Some(SERVICE),
        clear_marker: Some(DISABLE_FILE),
    })
    .await
}

// ---- Status ----------------------------------------------------------------

/// Pinned to the localapi UNIX socket, so the URL host is a placeholder.
/// The timeout keeps a wedged daemon from stacking up the 1 s client poll.
static LOCALAPI: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(1))
        .unix_socket(LOCALAPI_SOCKET)
        // tailscaled rejects requests whose Host it does not recognise.
        .default_headers(reqwest::header::HeaderMap::from_iter([(
            reqwest::header::HOST,
            reqwest::header::HeaderValue::from_static("local-tailscaled.sock"),
        )]))
        .build()
        .expect("failed to build the tailscaled localapi client")
});

/// Async source for the lazy `tailscale_status` property.
pub fn fetch_status() -> BoxFuture<'static, Prop> {
    Box::pin(async { Prop::TailscaleStatus(read_status().await) })
}

async fn is_installed() -> bool {
    Path::new(DAEMON_BIN).is_file() && dbus::unit_exists(SERVICE).await
}

async fn read_status() -> proto::TailscaleStatus {
    let installed = is_installed().await;
    let inactive = proto::TailscaleStatus {
        daemon_active: false,
        installed,
        ..Default::default()
    };

    if !installed {
        return inactive;
    }

    // Ask systemd first: hitting the socket when stopped would only produce
    // a connect error that says nothing about why.
    match dbus::unit_active_state(SERVICE).await {
        Ok(state) if state == "active" || state == "reloading" => {}
        Ok(_) => return inactive,
        Err(e) => {
            warn!("cannot read {SERVICE} state: {e:#}");
            return inactive;
        }
    }

    match localapi_get("status").await {
        Ok(status_json) => {
            // The settings the page offers to change; a failed read only
            // hides them, the status stands on its own.
            let prefs_json = localapi_get("prefs").await.unwrap_or_else(|e| {
                warn!("failed to read the tailscaled prefs: {e:#}");
                String::new()
            });
            let login_server = parse_prefs(&prefs_json)
                .map(|p| login_server::custom(&p.control_url).to_string())
                .unwrap_or_default();
            proto::TailscaleStatus {
                daemon_active: true,
                installed,
                status_json,
                prefs_json,
                login_server,
            }
        }
        Err(e) => {
            // The unit is up but not answering (still starting, or
            // wedged). Reported as "active with no status" rather than
            // "not active" so clients do not send the user off to the
            // installer over a transient failure.
            warn!("failed to read the tailscaled status: {e:#}");
            proto::TailscaleStatus {
                daemon_active: true,
                installed,
                ..Default::default()
            }
        }
    }
}

/// The prefs this module acts on, from the localapi `/v0/prefs` body.
#[derive(Deserialize)]
struct Prefs {
    #[serde(rename = "ControlURL", default)]
    control_url: String,
    #[serde(rename = "RouteAll", default)]
    route_all: bool,
    #[serde(rename = "CorpDNS", default)]
    corp_dns: bool,
}

fn parse_prefs(json: &str) -> Option<Prefs> {
    if json.is_empty() {
        return None;
    }
    serde_json::from_str(json)
        .inspect_err(|e| warn!("failed to parse the tailscaled prefs: {e}"))
        .ok()
}

async fn localapi_get(path: &str) -> eyre::Result<String> {
    let response = LOCALAPI
        .get(format!("http://local-tailscaled.sock/localapi/v0/{path}"))
        .send()
        .await
        .wrap_err("failed to query the tailscaled local API")?;

    let status = response.status();
    let body = response
        .text()
        .await
        .wrap_err("failed to read the tailscaled local API response")?;
    if !status.is_success() {
        bail!("the tailscaled local API returned {status}: {body}");
    }
    Ok(body)
}

// ---- CLI passthrough -------------------------------------------------------

/// Processes started by [`run_command`] and not yet reaped. Only these
/// can be signalled by [`terminate`], so a client cannot use the API to
/// kill arbitrary PIDs.
static SPAWNED: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Spawn `tailscale <args...>`. Returns as soon as it is running; its
/// output and exit reach every client as `Event.tailscale_command_event`
/// (interactive commands such as `up` print the login URL there).
pub async fn run_command(req: proto::RunTailscaleCommandRequest, bus: &Bus) -> eyre::Result<u32> {
    let mut child = Command::new(BIN)
        .args(&req.args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .wrap_err("failed to run the tailscale command")?;

    let pid = child
        .id()
        .ok_or_else(|| eyre!("the tailscale command exited before it could be tracked"))?;
    SPAWNED.lock().unwrap().insert(pid);

    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let bus = bus.clone();

    tokio::spawn(async move {
        let mut out_buf = [0u8; 1024];
        let mut err_buf = [0u8; 1024];
        let mut out_open = true;
        let mut err_open = true;

        let emit = |event| {
            bus.event(proto::Event {
                event: Some(proto::event::Event::TailscaleCommandEvent(
                    proto::TailscaleCommandEvent {
                        pid,
                        event: Some(event),
                    },
                )),
            });
        };
        // stdout/stderr are interleaved into one stream on purpose: the
        // client renders a single console pane.
        let output = |buf: &[u8]| {
            emit(proto::tailscale_command_event::Event::Output(
                String::from_utf8_lossy(buf).into_owned(),
            ));
        };

        loop {
            tokio::select! {
                status = child.wait() => {
                    // Drain what the child wrote before exiting, or its
                    // last line races the exit event and is lost.
                    while out_open {
                        let n = stdout.read(&mut out_buf).await.unwrap_or(0);
                        if n == 0 { out_open = false } else { output(&out_buf[..n]) }
                    }
                    while err_open {
                        let n = stderr.read(&mut err_buf).await.unwrap_or(0);
                        if n == 0 { err_open = false } else { output(&err_buf[..n]) }
                    }
                    SPAWNED.lock().unwrap().remove(&pid);
                    emit(proto::tailscale_command_event::Event::Exit(
                        // None = killed by a signal, e.g. by terminate().
                        proto::TailscaleCommandExit { exit_code: status.ok().and_then(|s| s.code()) },
                    ));
                    break;
                }
                read = stdout.read(&mut out_buf), if out_open => match read {
                    Ok(0) | Err(_) => out_open = false,
                    Ok(n) => output(&out_buf[..n]),
                },
                read = stderr.read(&mut err_buf), if err_open => match read {
                    Ok(0) | Err(_) => err_open = false,
                    Ok(n) => output(&err_buf[..n]),
                },
            }
        }
    });

    Ok(pid)
}

/// SIGTERM a process started by [`run_command`]. The exit still arrives
/// as an event, so the client learns about it the same way either way.
/// Log in to `req.login_server` (unset for Tailscale's own), running the
/// command [`login_server::login_args`] picks for the prefs as they are, as
/// [`run_command`] does. The outer error is a failure to run it.
pub async fn login(
    req: proto::TailscaleLoginRequest,
    bus: &Bus,
) -> eyre::Result<Result<u32, InvalidLoginServer>> {
    let target = match req.login_server.as_deref().map(login_server::parse) {
        None => String::new(),
        Some(Ok(target)) => target,
        Some(Err(e)) => return Ok(Err(e)),
    };
    // Unreadable prefs: the daemon is not answering, and the command will
    // say so better than a guess here.
    let prefs = match localapi_get("prefs").await {
        Ok(json) => parse_prefs(&json),
        Err(e) => {
            warn!("failed to read the tailscaled prefs before logging in: {e:#}");
            None
        }
    };
    let current = prefs.as_ref().map_or("", |p| p.control_url.as_str());
    let carried = prefs.as_ref().map(|p| Carried {
        accept_routes: p.route_all,
        accept_dns: p.corp_dns,
    });
    let args = login_server::login_args(&target, current, carried);
    tracing::info!("Tailscale login: tailscale {}", args.join(" "));
    run_command(proto::RunTailscaleCommandRequest { args }, bus)
        .await
        .map(Ok)
}

pub fn terminate(pid: u32) -> eyre::Result<()> {
    if !SPAWNED.lock().unwrap().contains(&pid) {
        bail!("PID {pid} was not started by this API, or has already exited");
    }
    // SAFETY: no safety requirements; kill(2) is only unsafe by virtue of
    // being an extern fn. The PID is one we spawned and have not reaped,
    // so it cannot have been recycled.
    if unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } != 0 {
        return Err(eyre::Report::new(std::io::Error::last_os_error()))
            .wrap_err(format!("failed to signal PID {pid}"));
    }
    Ok(())
}
