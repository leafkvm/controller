// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The system D-Bus connection and the systemd operations built on it.
//! Every user shares one lazily-opened connection.

use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use dbus::arg::{AppendAll, ReadAll, Variant};
use dbus::nonblock::{Proxy, SyncConnection};
use dbus::Path;

const TIMEOUT: Duration = Duration::from_secs(25);
const SYSTEMD: &str = "org.freedesktop.systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";

static DBUS: tokio::sync::OnceCell<Arc<SyncConnection>> = tokio::sync::OnceCell::const_new();

pub async fn system_bus() -> eyre::Result<&'static Arc<SyncConnection>> {
    DBUS.get_or_try_init(|| async {
        let (resource, conn) = dbus_tokio::connection::new_system_sync()
            .wrap_err("failed to connect to the system D-Bus")?;
        tokio::spawn(async move {
            let e = resource.await;
            tracing::error!("lost the system D-Bus connection: {e}");
        });
        eyre::Ok(conn)
    })
    .await
}

async fn manager<R: ReadAll + 'static, A: AppendAll>(method: &str, args: A) -> eyre::Result<R> {
    let conn = system_bus().await?;
    let proxy = Proxy::new(SYSTEMD, "/org/freedesktop/systemd1", TIMEOUT, conn.clone());
    Ok(proxy.method_call(SYSTEMD_MANAGER, method, args).await?)
}

async fn unit_job(method: &str, unit: &str, mode: &str) -> eyre::Result<()> {
    let _: (Path<'static>,) = manager(method, (unit, mode)).await?;
    Ok(())
}

pub async fn stop_service(service: &str) -> eyre::Result<()> {
    unit_job("StopUnit", service, "replace").await
}

pub async fn start_service(service: &str) -> eyre::Result<()> {
    unit_job("StartUnit", service, "replace").await
}

pub async fn restart_service(service: &str) -> eyre::Result<()> {
    unit_job("RestartUnit", service, "replace").await
}

pub async fn reload_or_restart_service(service: &str) -> eyre::Result<()> {
    unit_job("ReloadOrRestartUnit", service, "replace").await
}

pub async fn reboot() -> eyre::Result<()> {
    manager("Reboot", ()).await
}

/// Isolate a target: stop every unit it doesn't want, then start it.
pub async fn isolate_unit(unit: &str) -> eyre::Result<()> {
    unit_job("StartUnit", unit, "isolate").await
}

/// Clear a unit's failed state so a following start isn't refused by the
/// restart-rate limiter.
pub async fn reset_failed_service(service: &str) -> eyre::Result<()> {
    manager("ResetFailedUnit", (service,)).await
}

/// True when systemd has a unit file for `service` (enabled, disabled, static, ...).
pub async fn unit_exists(service: &str) -> bool {
    manager::<(String,), _>("GetUnitFileState", (service,))
        .await
        .is_ok()
}

/// A unit's systemd ActiveState: "active", "activating", "inactive",
/// "failed", "reloading". Errors when the unit is not known to systemd at
/// all — which for an optional add-on means "not installed".
pub async fn unit_active_state(service: &str) -> eyre::Result<String> {
    let (path,): (Path<'static>,) = manager("GetUnit", (service,)).await?;
    let conn = system_bus().await?;
    let (state,): (Variant<String>,) = Proxy::new(SYSTEMD, path, TIMEOUT, conn.clone())
        .method_call(
            "org.freedesktop.DBus.Properties",
            "Get",
            ("org.freedesktop.systemd1.Unit", "ActiveState"),
        )
        .await?;
    Ok(state.0)
}
