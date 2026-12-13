// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! LeafKVM device daemon.

use clap::Parser;
use color_eyre::eyre::{self, WrapErr as _};
use tokio::signal::unix::{signal, SignalKind};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

mod auth;
mod config;
mod dispatch;
mod error;
mod files;
mod gui;
mod input;
mod media;
mod net;
mod ota;
mod prod;
mod properties;
mod storage;
mod supervisor;
mod sys;
mod terminal;
mod transport;
mod usb;
mod utils;
mod vpn;

use supervisor::{OnExit, Supervisor};

// Use jemalloc instead of the system (glibc) malloc. The default
// glibc allocator on aarch64 retains memory in per-thread arenas
// indefinitely under our workload (sustained 60 fps video frame
// allocations across capture / encoder / WebRTC paths, each of
// which gets its own arena). On the device's 447 MB total RAM that
// pushed RSS toward 90 %+ overnight even though every `Vec<u8>` was
// being freed promptly by Rust drops. jemalloc returns unused pages
// to the OS aggressively and doesn't hit this pathology.
#[cfg(not(target_env = "msvc"))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[derive(Parser)]
#[command(name = "leafkvm-server")]
struct Cli {
    /// HTTP listen address for the API and the web UI.
    #[arg(long, env = "LEAFKVM_HTTP_BIND", default_value = "0.0.0.0:8080")]
    http_bind: std::net::SocketAddr,
    /// HTTPS listen address; serves the same routes. Bound only once the
    /// configured TLS mode yields a usable certificate.
    #[arg(long, env = "LEAFKVM_HTTPS_BIND", default_value = "0.0.0.0:8443")]
    https_bind: std::net::SocketAddr,
    /// Directory holding the built web UI: `index.html` plus the assets it
    /// references under /static. Omit to serve the API only — on the device
    /// the unit passes /usr/share/leafkvm-frontend. A path that isn't there
    /// is not an error: the UI 404s, and starts working if it appears.
    #[arg(long, env = "LEAFKVM_FRONTEND_DIR")]
    frontend_dir: Option<std::path::PathBuf>,
    /// Local control socket (UNIX, 0600); requests on it are implicitly
    /// the full tier — no token needed.
    #[arg(long, env = "LEAFKVM_CONTROL_SOCKET", default_value = "/run/leafkvm/control.sock")]
    control_socket: std::path::PathBuf,
    /// Directory holding config.json, the TLS pair, and saved WLAN
    /// networks.
    #[arg(long, env = "LEAFKVM_CONFIG_DIR", default_value = "/userdata/leafkvm")]
    config_dir: std::path::PathBuf,
    /// Root of the device file store (files.proto): EDIDs, ISO images,
    /// user files.
    #[arg(long, env = "LEAFKVM_FILES_DIR", default_value = "/userdata/leafkvm-files")]
    files_dir: std::path::PathBuf,
    /// UDP port shared by all WebRTC connections.
    #[arg(long, env = "LEAFKVM_WEBRTC_UDP_PORT", default_value_t = 58000)]
    webrtc_udp_port: u16,
    /// Wired network interface name.
    #[arg(long, env = "LEAFKVM_ETHERNET_INTERFACE", default_value = "end0")]
    ethernet_interface: String,
    /// Wireless network interface name.
    #[arg(long, env = "LEAFKVM_WLAN_INTERFACE", default_value = "wlan0")]
    wlan_interface: String,
    /// Directory of the OCR models (leafnn's PP-OCRv6_small build); without
    /// them OCR requests fail and nothing else changes.
    #[arg(long, env = "LEAFKVM_OCR_MODELS", default_value = "/userdata/ocr")]
    ocr_models: std::path::PathBuf,
    /// Seconds without OCR after which its models are unloaded.
    #[arg(long, env = "LEAFKVM_OCR_IDLE_UNLOAD", default_value_t = 60)]
    ocr_idle_unload: u64,
    #[arg(long, default_value_t = 2)]
    worker_threads: usize,
    #[arg(long, default_value_t = 128)]
    blocking_threads: usize,
}

fn main() -> eyre::Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    // Before the runtime exists: capability sets are per-thread and
    // inherited on spawn, so the drop must precede every thread. See
    // files::drop_dac_override for why the file store needs it.
    files::drop_dac_override().wrap_err("failed to drop CAP_DAC_OVERRIDE")?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(cli.worker_threads)
        .max_blocking_threads(cli.blocking_threads)
        .build()?
        .block_on(run(cli))
}

async fn run(cli: Cli) -> eyre::Result<()> {
    config::init(cli.config_dir)?;
    net::wlan_networks::init(config::wlan_networks_dir())?;
    auth::init(config::tokens_path())?;
    net::generate::set_ifnames(cli.ethernet_interface, cli.wlan_interface);
    sys::version::probe().await;

    let bus = properties::Bus::new();
    let mut registry = properties::Registry::new();
    files::init(cli.files_dir, bus.clone(), &mut registry)?;
    media::video::init(&mut registry);
    media::video::init_ocr(media::video::OcrSettings {
        models: cli.ocr_models,
        idle_unload: std::time::Duration::from_secs(cli.ocr_idle_unload),
    });
    input::init(&mut registry);
    usb::init(&mut registry);
    storage::init(&mut registry);
    net::init(&mut registry);
    ota::init(&mut registry);
    sys::init(&mut registry);
    // Before any consumer is spawned, so none computes with the UTC
    // placeholder and the OS symlink is right from the first second.
    sys::tz::init();
    vpn::init(&mut registry);
    let state = dispatch::AppState {
        registry: std::sync::Arc::new(registry),
        bus: bus.clone(),
    };

    let mut supervisor = Supervisor::new();
    let graceful_stop = CancellationToken::new();

    supervisor.spawn(
        "shutdown-signal",
        OnExit::Ignore,
        shutdown_on_signal(supervisor.shutdown_token(), graceful_stop.clone()),
    );
    supervisor.spawn(
        "property-broadcast",
        OnExit::Fatal,
        properties::broadcast_changes(bus.clone(), supervisor.shutdown_token()),
    );
    // Losing this one costs live updates for the file-backed properties,
    // which are still read fresh on connect; not worth the daemon.
    supervisor.spawn(
        "property-file-watch",
        OnExit::Ignore,
        properties::file_watch::run(bus.clone(), supervisor.shutdown_token()),
    );
    match &cli.frontend_dir {
        None => info!("no frontend directory configured; serving the API only"),
        Some(dir) if !dir.is_dir() => warn!(
            "frontend directory {} does not exist; the web UI will 404 until it does",
            dir.display()
        ),
        Some(_) => {}
    }
    let http_listener = transport::http::bind(cli.http_bind).await?;
    supervisor.spawn(
        "http",
        OnExit::Fatal,
        transport::http::serve(
            http_listener,
            cli.frontend_dir.clone(),
            state.clone(),
            supervisor.shutdown_token(),
        ),
    );
    // Not fatal: HTTPS only exists once TLS is configured, and plain HTTP
    // serves the same routes without it.
    supervisor.spawn(
        "https",
        OnExit::Ignore,
        transport::http::serve_tls(
            cli.https_bind,
            cli.frontend_dir,
            state.clone(),
            supervisor.shutdown_token(),
        ),
    );
    let local_listener = transport::http::bind_local(&cli.control_socket)?;
    supervisor.spawn(
        "http-local",
        OnExit::Fatal,
        transport::http::serve_local(local_listener, state, supervisor.shutdown_token()),
    );
    transport::webrtc::init(cli.webrtc_udp_port, supervisor.shutdown_token())?;
    supervisor.spawn(
        "webrtc-udp",
        OnExit::Fatal,
        transport::webrtc::recv_loop(supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "file-store-space",
        OnExit::Fatal,
        files::broadcast_space(bus.clone(), supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "file-store-watch",
        OnExit::Ignore,
        files::watch::run(supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "usb-gadget",
        OnExit::Fatal,
        usb::run(bus.clone(), supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "virtual-media",
        OnExit::Fatal,
        storage::run(bus.clone(), supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "input-hid",
        OnExit::Fatal,
        input::run(bus.clone(), supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "timezone",
        OnExit::Fatal,
        sys::tz::run(supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "mouse-jiggler",
        OnExit::Fatal,
        input::jiggler::run(supervisor.shutdown_token()),
    );
    supervisor.spawn(
        "ota-state",
        OnExit::Fatal,
        ota::run(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "video-bridge",
        OnExit::Fatal,
        media::video::run_bridge(supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "video-source",
        OnExit::Fatal,
        media::video::run_source(bus.clone(), supervisor.shutdown_token()),
    );
    // Best-effort: an EDID that cannot be applied costs the user control
    // over the source's output modes, not the KVM.
    #[cfg(feature = "device")]
    supervisor.spawn(
        "edid-apply",
        OnExit::Ignore,
        media::video::run_edid(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "vga-detect",
        OnExit::Ignore,
        media::video::run_vga_detect(supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "video-stream-info",
        OnExit::Fatal,
        media::video::run_stream_info(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "audio-capture",
        OnExit::Fatal,
        media::audio::run(supervisor.shutdown_token()),
    );
    // Network breakage must not take the daemon (and the KVM view of the
    // machine that might fix it) down, so these are all best-effort; the
    // applier retries on the next config change, the watchers internally.
    #[cfg(feature = "device")]
    supervisor.spawn(
        "net-apply",
        OnExit::Ignore,
        net::run_apply(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "net-wlan",
        OnExit::Ignore,
        net::run_wlan(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "net-ethernet-state",
        OnExit::Ignore,
        net::run_ethernet_state(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "net-wlan-state",
        OnExit::Ignore,
        net::run_wlan_state(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "net-poe",
        OnExit::Ignore,
        net::run_poe(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "vpn-install-state",
        OnExit::Fatal,
        vpn::run(bus.clone(), supervisor.shutdown_token()),
    );
    #[cfg(feature = "device")]
    supervisor.spawn(
        "ocr-install-state",
        OnExit::Fatal,
        media::video::run_ocr_install_state(bus.clone(), supervisor.shutdown_token()),
    );

    sys::sd_notify("READY=1").wrap_err("sd_notify READY=1 failed")?;
    // Arm hardware watchdog only after startup succeeds so startup failures stay out of a reset loop.
    supervisor.spawn(
        "watchdog",
        OnExit::Fatal,
        sys::watchdog::run(supervisor.shutdown_token(), graceful_stop),
    );

    supervisor.run().await
}

async fn shutdown_on_signal(
    shutdown: CancellationToken,
    graceful_stop: CancellationToken,
) -> eyre::Result<()> {
    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => info!("received SIGINT, shutting down"),
        _ = sigterm.recv() => info!("received SIGTERM, shutting down"),
        // Shutdown began elsewhere (fatal task); stop blocking the drain.
        _ = shutdown.cancelled() => return Ok(()),
    }
    if let Err(e) = sys::sd_notify("STOPPING=1") {
        warn!("sd_notify STOPPING=1 failed: {e}");
    }
    graceful_stop.cancel();
    shutdown.cancel();
    Ok(())
}
