// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Networking: wired config, wireless (station + AP), sharing modes, PoE.
//!
//! Split so the policy is host-testable: `generate`, `wpa_parse`,
//! `networkd`, `ntp`, `regdb` are pure (config text in/out, no device access)
//! and always compiled; everything touching D-Bus (`crate::sys::dbus`),
//! wpa_supplicant sockets, or evdev sits behind the `device` feature, with
//! stubs so the rest of the crate builds without it.
//!
//! Runtime layout (`device` feature):
//!   - `apply`: the reconciler. Config change -> full re-apply of
//!     networkd/timesyncd/hostapd/wpa_supplicant/nftables/hostname. Also owns
//!     `effective_sharing_mode`, which is runtime state — never
//!     persisted, recomputed on every apply.
//!   - `wlan`: actor owning all wpa_supplicant interaction — events,
//!     `wpa_state` polling (server-side; clients only receive pushes),
//!     scan/connect/disconnect/forget.
//!   - `links`, `poe`: watch networkd links and the PoE evdev switch,
//!     pushing `ethernet_state` / `wlan_state` / `poe_status`.
//!   - `netled`: the activity-LED property. Its truth is a marker file the
//!     applier does not own, so it is read live and watched by
//!     `properties::file_watch` rather than reconciled.

#[cfg_attr(not(feature = "device"), allow(dead_code))]
pub mod generate;
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod networkd;
pub mod ntp;
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod regdb;
pub mod wlan_networks;
pub mod wol;
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod wpa_parse;
#[cfg_attr(not(feature = "device"), allow(dead_code))]
mod wpa_printf;

#[cfg(feature = "device")]
mod apply;
#[cfg(feature = "device")]
mod links;
#[cfg(feature = "device")]
mod netled;
#[cfg(feature = "device")]
mod poe;
#[cfg(feature = "device")]
mod state;
#[cfg(feature = "device")]
pub mod wlan;
#[cfg(feature = "device")]
mod wpa_ctrl;

#[cfg(feature = "device")]
pub use real::*;
#[cfg(not(feature = "device"))]
pub use stub::*;

#[cfg(feature = "device")]
mod real {
    use std::sync::LazyLock;

    use leafkvm_common::proto::{self, property::Prop};

    use super::{generate, netled, state};
    use crate::properties::{PropertySource, Registry};

    pub use super::apply::run as run_apply;
    pub use super::links::{run_ethernet_state, run_wlan_state};
    pub use super::poe::run as run_poe;
    pub use super::wlan::run as run_wlan;

    /// Force a DHCPv4 renewal on the interface that carries the device's
    /// addresses (the bridge in bridge mode, the ethernet interface otherwise).
    /// Bare ack; the refreshed lease reaches clients as an ethernet_state push.
    pub async fn renew_dhcp_lease() -> color_eyre::eyre::Result<()> {
        let bridged = *state::EFFECTIVE_SHARING_MODE.borrow()
            == Some(proto::NetworkSharingMode::EthToWifiBridge as i32);
        let name = if bridged {
            generate::BRIDGE_INTERFACE
        } else {
            generate::ethernet_ifname()
        };
        super::links::renew_link(name).await
    }

    pub fn init(registry: &mut Registry) {
        registry.register(Box::new(EthernetStateSource));
        registry.register(Box::new(PoeStatusSource));
        registry.register(Box::new(EffectiveSharingModeSource));
        netled::init(registry);
        registry.register(Box::new(WlanCountryListSource));
        registry.register(Box::new(WlanStateSource));
        registry.register(Box::new(WpaStateSource));
        registry.register(Box::new(WlanScanStateSource));
    }

    struct EthernetStateSource;
    impl PropertySource for EthernetStateSource {
        fn number(&self) -> u32 {
            Prop::EthernetState(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            state::ETHERNET_STATE
                .borrow()
                .clone()
                .map(Prop::EthernetState)
        }
    }

    struct WlanStateSource;
    impl PropertySource for WlanStateSource {
        fn number(&self) -> u32 {
            Prop::WlanState(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            state::WLAN_STATE.borrow().clone().map(Prop::WlanState)
        }
    }

    struct WpaStateSource;
    impl PropertySource for WpaStateSource {
        fn number(&self) -> u32 {
            Prop::WpaState(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            state::WPA_STATE.borrow().clone().map(Prop::WpaState)
        }
    }

    struct WlanScanStateSource;
    impl PropertySource for WlanScanStateSource {
        fn number(&self) -> u32 {
            Prop::WlanScanState(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            state::WLAN_SCAN.borrow().clone().map(Prop::WlanScanState)
        }
    }

    struct PoeStatusSource;
    impl PropertySource for PoeStatusSource {
        fn number(&self) -> u32 {
            Prop::PoeStatus(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            state::POE_POWERED
                .borrow()
                .map(|powered| Prop::PoeStatus(proto::PoeStatus { powered }))
        }
    }

    struct EffectiveSharingModeSource;
    impl PropertySource for EffectiveSharingModeSource {
        fn number(&self) -> u32 {
            Prop::EffectiveSharingMode(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            state::EFFECTIVE_SHARING_MODE
                .borrow()
                .map(|mode| Prop::EffectiveSharingMode(proto::EffectiveSharingMode { mode }))
        }
    }

    /// Static per firmware build, so read once.
    static REGDB_COUNTRIES: LazyLock<Vec<String>> = LazyLock::new(|| {
        super::regdb::regdb_countries("/lib/firmware/regulatory.db").unwrap_or_else(|e| {
            tracing::warn!("failed to read regulatory.db: {e:#}");
            Vec::new()
        })
    });

    struct WlanCountryListSource;
    impl PropertySource for WlanCountryListSource {
        fn number(&self) -> u32 {
            Prop::WlanCountryList(Default::default()).number()
        }
        fn current(&self) -> Option<Prop> {
            Some(Prop::WlanCountryList(proto::WlanCountryList {
                countries: REGDB_COUNTRIES.clone(),
            }))
        }
    }
}

#[cfg(not(feature = "device"))]
mod stub {
    use crate::properties::Registry;

    pub fn init(_registry: &mut Registry) {}

    pub async fn renew_dhcp_lease() -> color_eyre::eyre::Result<()> {
        color_eyre::eyre::bail!("server built without network support");
    }

    pub mod wlan {
        use color_eyre::eyre::{self, bail};
        use leafkvm_common::proto;

        const UNAVAILABLE: &str = "server built without network support";

        pub async fn scan() -> eyre::Result<()> {
            bail!(UNAVAILABLE);
        }
        pub async fn connect(_req: proto::ConnectWlanRequest) -> eyre::Result<()> {
            bail!(UNAVAILABLE);
        }
        pub async fn disconnect(_ssid: String) -> eyre::Result<()> {
            bail!(UNAVAILABLE);
        }
        pub async fn forget(_ssid: String) -> eyre::Result<()> {
            bail!(UNAVAILABLE);
        }
    }
}
