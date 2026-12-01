// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The network reconciler: config in, running system out.
//!
//! [`run`] owns the loop — apply once at startup, then re-apply whenever a
//! network-relevant slice of the config changes. All applies (including
//! the wlan actor's connect path) serialize on one mutex, so no two
//! writers ever interleave file writes and service restarts.
//!
//! Steps are independent: a hostapd failure must not leave ethernet
//! unconfigured, so each step logs and the first error is reported only
//! after every step ran.

use std::path::Path;

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto::{self, NetworkSharingMode};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::{generate, state};
use crate::config;
use crate::properties::Bus;
use crate::sys::dbus;

const WPA_SUPPLICANT_SERVICE: &str = "wpa_supplicant-userdata.service";
const HOSTAPD_SERVICE: &str = "hostapd-userdata.service";

const WLAN_CONFIG_DIR: &str = "/userdata/wlan-config";
const WPA_SUPPLICANT_CONFIG: &str = "/userdata/wlan-config/wpa_supplicant.conf";
const HOSTAPD_CONFIG: &str = "/userdata/wlan-config/hostapd.conf";
const SYSTEMD_NETWORK_DIR: &str = "/etc/systemd/network";
const NFT_TEMPFILE: &str = "/run/network_sharing.nft";

/// Serializes every apply, including the wlan actor's connect-time one.
static APPLY_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ---- File plumbing ----------------------------------------------------------

fn delete_if_exists(path: &str) -> eyre::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).wrap_err_with(|| format!("failed to remove {path}")),
    }
}

/// Write `content` to `path` (fsynced) only when it differs; the return
/// value drives "restart only what actually changed". World-readable on
/// purpose: systemd-networkd reads its files as an unprivileged user.
fn write_if_changed(path: &str, content: &str) -> eyre::Result<bool> {
    if matches!(std::fs::read_to_string(path), Ok(existing) if existing == content) {
        return Ok(false);
    }
    std::fs::write(path, content).wrap_err_with(|| format!("failed to write {path}"))?;
    std::fs::File::open(path)?.sync_all()?;
    Ok(true)
}

async fn run_checked(cmd: &str, args: &[&str]) -> eyre::Result<()> {
    let output = Command::new(cmd)
        .args(args)
        .output()
        .await
        .wrap_err_with(|| format!("failed to execute {cmd}"))?;
    if !output.status.success() {
        eyre::bail!(
            "{cmd} {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

// ---- Individual steps -------------------------------------------------------

/// Write the networkd files for one interface; true = something changed
/// and networkd needs a restart.
fn write_networkd_config(
    interface: &generate::Interface,
    sharing_mode: NetworkSharingMode,
    ipv6_mode: proto::Ipv6Mode,
    mdns_mode: proto::MdnsMode,
    custom_ntp: bool,
) -> eyre::Result<bool> {
    let mut changed = false;
    if matches!(interface.link, generate::Link::Bridge) {
        let netdev = format!("{SYSTEMD_NETWORK_DIR}/{}.netdev", interface.name);
        if interface.disabled {
            changed |= delete_if_exists(&netdev)?;
        } else {
            changed |= write_if_changed(
                &netdev,
                &format!("[NetDev]\nName={}\nKind=bridge\n", interface.name),
            )?;
        }
    }
    changed |= write_if_changed(
        &format!("{SYSTEMD_NETWORK_DIR}/{}.network", interface.name),
        &generate::networkd_config(interface, sharing_mode, ipv6_mode, mdns_mode, custom_ntp),
    )?;
    Ok(changed)
}

async fn restart_networkd() -> eyre::Result<()> {
    dbus::reset_failed_service("systemd-networkd.service").await?;
    dbus::restart_service("systemd-networkd.service").await
}

/// Bring the right wireless daemon (hostapd / wpa_supplicant / neither)
/// into line with the wlan interface config. `no_restart` suppresses the
/// service restart when the caller will RECONFIGURE over the control
/// socket instead (the connect path — a restart would drop the link).
async fn apply_wlan_daemon(
    interface: &generate::Interface,
    sharing_mode: NetworkSharingMode,
    no_restart: bool,
) -> eyre::Result<()> {
    std::fs::create_dir_all(WLAN_CONFIG_DIR)?;

    if interface.disabled {
        if matches!(
            interface.link,
            generate::Link::Ap(_) | generate::Link::Station(_)
        ) {
            dbus::stop_service(WPA_SUPPLICANT_SERVICE).await?;
            dbus::stop_service(HOSTAPD_SERVICE).await?;
            delete_if_exists(HOSTAPD_CONFIG)?;
            delete_if_exists(WPA_SUPPLICANT_CONFIG)?;
            run_checked("rfkill", &["block", "wlan"]).await?;
        }
        return Ok(());
    }

    match &interface.link {
        generate::Link::Ap(ap) => {
            run_checked("rfkill", &["unblock", "wlan"]).await?;
            let bridged = sharing_mode == NetworkSharingMode::EthToWifiBridge;
            let cfg = generate::hostapd_config(ap, &interface.wlan_country, bridged);
            let cfg_changed = write_if_changed(HOSTAPD_CONFIG, &cfg)?;

            dbus::stop_service(WPA_SUPPLICANT_SERVICE).await?;
            delete_if_exists(WPA_SUPPLICANT_CONFIG)?;
            if !no_restart && cfg_changed {
                dbus::reset_failed_service(HOSTAPD_SERVICE).await?;
                dbus::restart_service(HOSTAPD_SERVICE).await?;
            }
        }
        generate::Link::Station(profiles) => {
            run_checked("rfkill", &["unblock", "wlan"]).await?;
            let cfg = generate::wpa_supplicant_config(profiles, &interface.wlan_country);
            let cfg_changed = write_if_changed(WPA_SUPPLICANT_CONFIG, &cfg)?;

            dbus::stop_service(HOSTAPD_SERVICE).await?;
            delete_if_exists(HOSTAPD_CONFIG)?;
            if !no_restart && cfg_changed {
                dbus::reset_failed_service(WPA_SUPPLICANT_SERVICE).await?;
                // Reload = SIGHUP = re-read config without dropping the
                // association when the running networks didn't change.
                dbus::reload_or_restart_service(WPA_SUPPLICANT_SERVICE).await?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Remove runtime state left behind by a disabled interface. Physical links
/// keep their kernel addresses until flushed; virtual links created by us must
/// be deleted explicitly because restarting networkd preserves them.
async fn cleanup_if_disabled(interface: &generate::Interface) -> eyre::Result<()> {
    if !interface.disabled || !Path::new(&format!("/sys/class/net/{}", interface.name)).exists() {
        return Ok(());
    }
    if matches!(interface.link, generate::Link::Bridge) {
        run_checked(
            "ip",
            &["link", "delete", "dev", &interface.name, "type", "bridge"],
        )
        .await
    } else {
        run_checked("ip", &["addr", "flush", "dev", &interface.name]).await
    }
}

async fn apply_nftables(sharing_mode: NetworkSharingMode) -> eyre::Result<()> {
    let rules = generate::nftables_rules(sharing_mode);
    if rules.is_empty() {
        delete_if_exists(NFT_TEMPFILE)?;
        // The table may not exist; that's fine.
        let _ = Command::new("nft")
            .args(["delete", "table", "ip", "network_sharing"])
            .output()
            .await;
    } else if write_if_changed(NFT_TEMPFILE, &rules)? {
        run_checked("nft", &["-f", NFT_TEMPFILE]).await?;
    }
    Ok(())
}

fn apply_hostname(network: &proto::NetworkConfig) {
    let hostname = config::hostname(Some(network));
    let bytes = hostname.as_bytes();
    let res = unsafe { libc::sethostname(bytes.as_ptr() as *const std::ffi::c_char, bytes.len()) };
    if res != 0 {
        tracing::warn!(
            "sethostname({hostname:?}) failed: {}",
            std::io::Error::last_os_error()
        );
    }
}

// ---- The apply --------------------------------------------------------------

fn refresh_effective_mode(cfg: &proto::DeviceConfig, bus: &Bus) -> NetworkSharingMode {
    let mode = generate::effective_sharing_mode(cfg);
    state::publish(&state::EFFECTIVE_SHARING_MODE, mode as i32, bus, |mode| {
        proto::property::Prop::EffectiveSharingMode(proto::EffectiveSharingMode { mode })
    });
    mode
}

/// Reconcile networkd, NTP, wireless daemon, nftables, and hostname with the
/// current config. Steps run independently; returns the first failure.
pub async fn apply_network_stack(bus: &Bus, no_restart_wlan: bool) -> eyre::Result<()> {
    let _lock = APPLY_MUTEX.lock().await;
    tracing::info!("applying network configuration");

    let cfg = config::read().clone();
    let mut network = cfg.network.clone().unwrap_or_default();
    network.ntp_servers = super::ntp::sanitize_servers(&network.ntp_servers);
    let wlan = cfg.wlan.clone().unwrap_or_default();
    let sharing_mode = refresh_effective_mode(&cfg, bus);

    let bridge = generate::bridge_interface(&network, sharing_mode)
        .map_err(|e| eyre::eyre!("invalid bridge config: {e}"))?;
    let ethernet = generate::ethernet_interface(&network)
        .map_err(|e| eyre::eyre!("invalid ethernet config: {e}"))?;
    let wlan_if = generate::wlan_interface(&wlan, &super::wlan_networks::list_with_candidate());

    let mut first_error: eyre::Result<()> = Ok(());
    let mut record = |step: &str, res: eyre::Result<()>| {
        if let Err(e) = res {
            tracing::error!("network apply step `{step}` failed: {e:#}");
            if first_error.is_ok() {
                first_error = Err(e.wrap_err(format!("network apply step `{step}` failed")));
            }
        }
    };

    use std::sync::atomic::{AtomicBool, Ordering};
    static NETWORKD_RESTART_PENDING: AtomicBool = AtomicBool::new(false);
    let mut networkd_changed = NETWORKD_RESTART_PENDING.load(Ordering::Relaxed);
    for interface in [&bridge, &ethernet, &wlan_if] {
        match write_networkd_config(
            interface,
            sharing_mode,
            network.ipv6_mode(),
            network.mdns_mode(),
            !network.ntp_servers.is_empty(),
        ) {
            Ok(changed) => networkd_changed |= changed,
            Err(e) => record(&format!("networkd config {}", interface.name), Err(e)),
        }
    }
    if networkd_changed {
        NETWORKD_RESTART_PENDING.store(true, Ordering::Relaxed);
        let result = restart_networkd().await;
        if result.is_ok() {
            NETWORKD_RESTART_PENDING.store(false, Ordering::Relaxed);
        }
        record("restart networkd", result);
    }

    record(
        "NTP configuration",
        super::ntp::apply(&network.ntp_servers).await,
    );

    record(
        "wlan daemon",
        apply_wlan_daemon(&wlan_if, sharing_mode, no_restart_wlan).await,
    );
    for interface in [&bridge, &ethernet, &wlan_if] {
        record(
            &format!("cleanup {}", interface.name),
            cleanup_if_disabled(interface).await,
        );
    }
    record("nftables", apply_nftables(sharing_mode).await);
    apply_hostname(&network);

    first_error
}

// ---- The reconciler task ----------------------------------------------------

fn relevant(
    cfg: &proto::DeviceConfig,
) -> (Option<proto::NetworkConfig>, Option<proto::WlanConfig>) {
    (cfg.network.clone(), cfg.wlan.clone())
}

/// Apply once at startup, then on every relevant config change (retrying
/// failures every 30 s).
pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut config_rx = config::subscribe();
    let mut prev = relevant(&config_rx.borrow());

    let mut retry = apply_network_stack(&bus, false).await.is_err();

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)), if retry => {
                retry = apply_network_stack(&bus, false).await.is_err();
            }
            res = config_rx.changed() => {
                if res.is_err() {
                    return Ok(()); // store dropped: shutting down
                }
                let current = relevant(&config_rx.borrow_and_update());
                if current == prev {
                    continue;
                }
                prev = current;
                retry = apply_network_stack(&bus, false).await.is_err();
            }
        }
    }
}
