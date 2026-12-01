// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Push `ethernet_state` / `wlan_state` whenever systemd-networkd's view
//! of the link changes. Server-side watching, so clients never poll.

use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use dbus::arg::{AppendAll, ReadAll};
use dbus::message::MatchRule;
use dbus::nonblock::{Proxy, SyncConnection};
use dbus::Path;
use futures_util::{Stream, StreamExt as _};
use leafkvm_common::proto::{self, property::Prop};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::generate::{ethernet_ifname, wlan_ifname, BRIDGE_INTERFACE};
use super::{networkd, state};
use crate::properties::Bus;
use crate::sys::dbus::system_bus;

const DBUS_TIMEOUT: Duration = Duration::from_secs(25);
const NETWORKD: &str = "org.freedesktop.network1";
const NETWORKD_MANAGER: &str = "org.freedesktop.network1.Manager";

/// Retry delay when the link doesn't exist yet (bridge before its first
/// bridge-mode apply, wlan during a mode switch).
const RETRY: Duration = Duration::from_secs(1);
/// The D-Bus signal covers operational-state flips; a slow full refresh
/// catches what it doesn't (address/lease details).
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// Follows the bridge in bridge mode (where addresses live) and the ethernet
/// interface otherwise.
pub async fn run_ethernet_state(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut effective_rx = state::EFFECTIVE_SHARING_MODE.subscribe();
    loop {
        // Before the first apply, default to the ethernet interface.
        let bridged = *effective_rx.borrow_and_update()
            == Some(proto::NetworkSharingMode::EthToWifiBridge as i32);
        let name = if bridged {
            BRIDGE_INTERFACE
        } else {
            ethernet_ifname()
        };
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = effective_rx.changed() => continue, // target interface moved
            res = watch_link(name, &state::ETHERNET_STATE, &Prop::EthernetState, &bus) => {
                if let Err(e) = res {
                    tracing::debug!("{name} state watch: {e:#}");
                }
                tokio::select! {
                    _ = shutdown.cancelled() => return Ok(()),
                    _ = effective_rx.changed() => {}
                    _ = tokio::time::sleep(RETRY) => {}
                }
            }
        }
    }
}

pub async fn run_wlan_state(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            res = watch_link(wlan_ifname(), &state::WLAN_STATE, &Prop::WlanState, &bus) => {
                if let Err(e) = res {
                    tracing::debug!("wlan0 state watch: {e:#}");
                }
                tokio::select! {
                    _ = shutdown.cancelled() => return Ok(()),
                    _ = tokio::time::sleep(RETRY) => {}
                }
            }
        }
    }
}

/// Follow one link until its property stream ends (link destroyed) or an
/// error. The caller owns retry pacing and shutdown.
async fn watch_link(
    name: &str,
    channel: &watch::Sender<Option<proto::NetworkState>>,
    to_prop: &(impl Fn(proto::NetworkState) -> Prop + Clone),
    bus: &Bus,
) -> eyre::Result<()> {
    let mut stream = watch_link_properties(name).await?;
    refresh(name, channel, to_prop, bus).await?;

    let mut timer = tokio::time::interval(REFRESH_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer.reset(); // the initial refresh just happened

    loop {
        tokio::select! {
            _ = timer.tick() => refresh(name, channel, to_prop, bus).await?,
            item = stream.next() => {
                if item.is_none() {
                    eyre::bail!("property stream for {name} ended");
                }
                refresh(name, channel, to_prop, bus).await?;
            }
        }
    }
}

async fn refresh(
    name: &str,
    channel: &watch::Sender<Option<proto::NetworkState>>,
    to_prop: &(impl Fn(proto::NetworkState) -> Prop + Clone),
    bus: &Bus,
) -> eyre::Result<()> {
    let json = describe_link(name).await?;
    let network_state = networkd::parse_network_state(&json)
        .wrap_err_with(|| format!("failed to parse networkd description of {name}"))?;
    state::publish(channel, network_state, bus, to_prop.clone());
    Ok(())
}

async fn network<R: ReadAll + 'static, A: AppendAll>(method: &str, args: A) -> eyre::Result<R> {
    let conn = system_bus().await?;
    let proxy = Proxy::new(
        NETWORKD,
        "/org/freedesktop/network1",
        DBUS_TIMEOUT,
        conn.clone(),
    );
    Ok(proxy.method_call(NETWORKD_MANAGER, method, args).await?)
}

/// networkd's full JSON description of one link.
async fn describe_link(name: &str) -> eyre::Result<String> {
    let (idx, _): (i32, Path<'static>) = network("GetLinkByName", (name,)).await?;
    let (json,): (String,) = network("DescribeLink", (idx,)).await?;
    Ok(json)
}

/// Force networkd's DHCPv4 client on one link to renew its lease (what
/// `networkctl renew` does).
pub(super) async fn renew_link(name: &str) -> eyre::Result<()> {
    let (idx, _): (i32, Path<'static>) = network("GetLinkByName", (name,)).await?;
    network("RenewLink", (idx,)).await
}

/// A stream that yields whenever any networkd property of the link
/// changes. Errors if the link does not exist yet.
async fn watch_link_properties(name: &str) -> eyre::Result<impl Stream<Item = ()>> {
    /// Dropping a `MsgMatch` does not remove the match.
    struct Unmatch(Arc<SyncConnection>, dbus::channel::Token);
    impl Drop for Unmatch {
        fn drop(&mut self) {
            let (conn, token) = (self.0.clone(), self.1);
            tokio::spawn(async move { conn.remove_match(token).await });
        }
    }
    let (_, path): (i32, Path<'static>) = network("GetLinkByName", (name,)).await?;
    let rule = MatchRule::new_signal("org.freedesktop.DBus.Properties", "PropertiesChanged")
        .with_sender(NETWORKD)
        .with_path(path);
    let conn = system_bus().await?;
    let (m, stream) = conn.add_match(rule).await?.msg_stream();
    let guard = Unmatch(conn.clone(), m.token());
    Ok(stream.map(move |_| {
        let _ = (&guard, &m);
    }))
}
