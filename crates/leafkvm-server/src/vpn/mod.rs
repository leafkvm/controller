// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Tailscale integration (vpn.proto): the installer that puts the
//! binaries on the device, the daemon's status, and a passthrough for the
//! `tailscale` CLI.
//!
//! Three properties, wired very differently because their sources are:
//!   - `vpn_install_state`: owned here. The installer writes a watch
//!     channel, [`run`] mirrors it onto the bus, so an install started by
//!     one client is followed by all of them (and by a client that
//!     connects mid-install, via the burst).
//!   - `tailscale_status`: owned by tailscaled, reachable only over its
//!     localapi socket. Nothing to watch and nothing worth polling
//!     server-side, so it is a [lazy] property with an *async* source —
//!     a client's request_property awaits the socket read and gets the
//!     answer in its response.
//!   - `tailscale_enabled`: owned by a marker file the unit conditions
//!     on, which anyone with a shell can move. Read live, written
//!     through, and watched by `properties::file_watch` — the `/userdata/netled.off`
//!     pattern.
//!
//! Behind the `device` feature with the rest of the systemd/D-Bus code: this
//! subsystem is nothing but a systemd unit, a UNIX socket and a
//! subprocess. Without it the actions answer "not available".

#[cfg(feature = "device")]
mod installer;
// Only `tailscale` uses it; without the device feature it is built for its tests.
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod login_server;
#[cfg(feature = "device")]
mod tailscale;

#[cfg(feature = "device")]
pub use real::*;
#[cfg(not(feature = "device"))]
pub use stub::*;

#[cfg(feature = "device")]
mod real {
    use color_eyre::eyre;
    use leafkvm_common::proto::{self, property::Prop};
    use tokio_util::sync::CancellationToken;

    use super::{installer, tailscale};
    use crate::properties::{Bus, PropertySource, Registry};

    pub use super::tailscale::{login, run_command, start_install, terminate};

    pub async fn cancel_install() -> eyre::Result<()> {
        installer::cancel().await
    }

    pub fn init(registry: &mut Registry) {
        registry.register(Box::new(InstallStateSource));
        registry.register(Box::new(tailscale::EnabledSource));
        crate::properties::file_watch::register(tailscale::DISABLE_FILE, tailscale::enabled_prop);
        registry.register_async(
            Prop::TailscaleStatus(Default::default()).number(),
            tailscale::fetch_status,
        );
    }

    struct InstallStateSource;

    impl PropertySource for InstallStateSource {
        fn number(&self) -> u32 {
            Prop::VpnInstallState(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            Some(Prop::VpnInstallState(installer::STATE.borrow().clone()))
        }
    }

    pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
        let mut rx = installer::STATE.subscribe();
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return Ok(()),
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Ok(()); // sender dropped: shutting down
                    }
                    let state: proto::VpnInstallState = rx.borrow_and_update().clone();
                    bus.property(Prop::VpnInstallState(state));
                }
            }
        }
    }
}

#[cfg(not(feature = "device"))]
mod stub {
    use color_eyre::eyre::{self, bail};
    use leafkvm_common::proto;

    use crate::properties::{Bus, Registry};

    const UNAVAILABLE: &str = "server built without network support";

    /// No VPN properties are registered when built without the `device` feature.
    pub fn init(_registry: &mut Registry) {}

    pub async fn start_install(_req: proto::StartTailscaleInstallRequest) -> eyre::Result<()> {
        bail!(UNAVAILABLE);
    }
    pub async fn cancel_install() -> eyre::Result<()> {
        bail!(UNAVAILABLE);
    }
    pub async fn run_command(
        _req: proto::RunTailscaleCommandRequest,
        _bus: &Bus,
    ) -> eyre::Result<u32> {
        bail!(UNAVAILABLE);
    }
    pub async fn login(
        _req: proto::TailscaleLoginRequest,
        _bus: &Bus,
    ) -> eyre::Result<Result<u32, super::login_server::InvalidLoginServer>> {
        bail!(UNAVAILABLE);
    }
    pub fn terminate(_pid: u32) -> eyre::Result<()> {
        bail!(UNAVAILABLE);
    }
}
