// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime network state: watch channels owned by the net tasks and read
//! by the property sources. `None` = not known yet, so the property is
//! skipped in the on-connect burst instead of reporting a made-up value.

use std::sync::LazyLock;

use leafkvm_common::proto;
use tokio::sync::watch;

use crate::properties::Bus;

pub static EFFECTIVE_SHARING_MODE: LazyLock<watch::Sender<Option<i32>>> =
    LazyLock::new(|| watch::channel(None).0);

pub static WPA_STATE: LazyLock<watch::Sender<Option<proto::WpaState>>> =
    LazyLock::new(|| watch::channel(None).0);

pub static WLAN_SCAN: LazyLock<watch::Sender<Option<proto::WlanScanState>>> =
    LazyLock::new(|| watch::channel(None).0);

pub static ETHERNET_STATE: LazyLock<watch::Sender<Option<proto::NetworkState>>> =
    LazyLock::new(|| watch::channel(None).0);

pub static WLAN_STATE: LazyLock<watch::Sender<Option<proto::NetworkState>>> =
    LazyLock::new(|| watch::channel(None).0);

pub static POE_POWERED: LazyLock<watch::Sender<Option<bool>>> =
    LazyLock::new(|| watch::channel(None).0);

/// Store `value` in `channel` and broadcast the corresponding property if
/// it changed. Producers funnel every update through this so the watch
/// value and what clients saw never diverge.
pub fn publish<T: PartialEq + Clone>(
    channel: &watch::Sender<Option<T>>,
    value: T,
    bus: &Bus,
    to_prop: impl Fn(T) -> proto::property::Prop,
) {
    let changed = channel.send_if_modified(|current| {
        if current.as_ref() == Some(&value) {
            return false;
        }
        *current = Some(value.clone());
        true
    });
    if changed {
        bus.property(to_prop(value));
    }
}
