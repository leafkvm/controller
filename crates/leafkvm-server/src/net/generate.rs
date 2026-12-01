// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Desired network state and the config files that express it.
//!
//! [`Interface`] is the internal model of one link (ethernet / wlan / bridge)
//! built from the persisted `NetworkConfig`/`WlanConfig`; the generators
//! turn it into systemd-networkd, hostapd, wpa_supplicant, and nftables
//! configuration text. Everything here is pure so it host-tests without
//! the device services.

use std::fmt::Write as _;
use std::net::Ipv4Addr;

use leafkvm_common::proto::{self, NetworkSharingMode};

use super::wpa_printf::wpa_config_encode;

pub const BRIDGE_INTERFACE: &str = "br-leafkvm";

/// Interface names (--ethernet-interface / --wlan-interface, also
/// settable via environment; defaults live in the clap struct). Set once
/// at startup, before any net task or request handler runs.
static IFNAMES: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();

pub fn set_ifnames(ethernet: String, wlan: String) {
    IFNAMES
        .set((ethernet, wlan))
        .expect("set_ifnames called twice");
}

pub fn ethernet_ifname() -> &'static str {
    &IFNAMES.get().expect("set_ifnames not called").0
}

pub fn wlan_ifname() -> &'static str {
    &IFNAMES.get().expect("set_ifnames not called").1
}
/// Regulatory domain used when nothing is configured or detected: "world",
/// the most restrictive set.
pub const DEFAULT_COUNTRY: &str = "00";

// ---- Model ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Band {
    Ghz24,
    Ghz5,
}

/// AP channel bandwidth. 5 GHz only; [`Band::Ghz24`] is always 20 MHz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelWidth {
    Mhz20,
    Mhz40,
    Mhz80,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ap {
    pub ssid: String,
    pub band: Band,
    pub psk: Option<String>,
    /// 0 = auto.
    pub channel: u32,
    pub channel_width: ChannelWidth,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StationAuth {
    Open,
    Psk(String),
    Eap { username: String, password: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationProfile {
    pub ssid: String,
    pub auth: StationAuth,
}

impl From<&proto::WlanNetwork> for StationProfile {
    fn from(n: &proto::WlanNetwork) -> Self {
        use proto::wlan_network::Auth;
        Self {
            ssid: n.ssid.clone(),
            auth: match &n.auth {
                None => StationAuth::Open,
                Some(Auth::Psk(psk)) => StationAuth::Psk(psk.clone()),
                Some(Auth::Eap(eap)) => StationAuth::Eap {
                    username: eap.username.clone(),
                    password: eap.password.clone(),
                },
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Ethernet { mac_override: Option<String> },
    Ap(Ap),
    Station(Vec<StationProfile>),
    Bridge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticV4 {
    pub addr: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub dhcp_server: Option<proto::DhcpServerConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressV4 {
    None,
    Dhcp,
    Static(StaticV4),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub link: Link,
    pub addr_v4: AddressV4,
    pub disabled: bool,
    pub wlan_country: String,
}

// ---- Building the model from config -----------------------------------------

/// Validate the static-IPv4 block; also the shared set_property check so a
/// bad address is rejected at set time, not discovered by the applier.
pub fn validate_ipv4_static(v4: &proto::Ipv4StaticConfig) -> Result<StaticV4, String> {
    let addr: Ipv4Addr = v4
        .address
        .parse()
        .map_err(|_| format!("invalid address: {:?}", v4.address))?;
    let netmask: Ipv4Addr = v4
        .netmask
        .parse()
        .map_err(|_| format!("invalid netmask: {:?}", v4.netmask))?;
    let prefix = leafkvm_common::utils::ipv4_mask_to_prefix(netmask)
        .map_err(|_| format!("non-contiguous netmask: {netmask}"))?;
    let gateway = v4
        .gateway
        .as_ref()
        .map(|g| g.parse().map_err(|_| format!("invalid gateway: {g:?}")))
        .transpose()?;
    let dns = v4
        .dns
        .iter()
        .map(|d| d.parse().map_err(|_| format!("invalid DNS server: {d:?}")))
        .collect::<Result<Vec<Ipv4Addr>, String>>()?;
    Ok(StaticV4 {
        addr,
        prefix,
        gateway,
        dns,
        dhcp_server: v4.dhcp_server,
    })
}

fn address_v4(config: &proto::NetworkConfig) -> Result<AddressV4, String> {
    match config.ipv4_mode() {
        proto::Ipv4Mode::Dhcp => Ok(AddressV4::Dhcp),
        proto::Ipv4Mode::Disabled => Ok(AddressV4::None),
        proto::Ipv4Mode::Static => {
            let v4 = config
                .ipv4_static
                .as_ref()
                .ok_or("static ipv4 mode requires ipv4_static")?;
            Ok(AddressV4::Static(validate_ipv4_static(v4)?))
        }
    }
}

pub fn ethernet_interface(config: &proto::NetworkConfig) -> Result<Interface, String> {
    Ok(Interface {
        name: ethernet_ifname().to_string(),
        link: Link::Ethernet {
            mac_override: config.mac_override.clone(),
        },
        addr_v4: address_v4(config)?,
        disabled: config.disable_ethernet,
        wlan_country: String::new(),
    })
}

/// The bridge carries the ethernet interface's address configuration and exists
/// only in bridge sharing mode.
pub fn bridge_interface(
    config: &proto::NetworkConfig,
    effective_mode: NetworkSharingMode,
) -> Result<Interface, String> {
    Ok(Interface {
        name: BRIDGE_INTERFACE.to_string(),
        link: Link::Bridge,
        addr_v4: address_v4(config)?,
        disabled: effective_mode != NetworkSharingMode::EthToWifiBridge,
        wlan_country: String::new(),
    })
}

pub fn wlan_interface(
    wlan: &proto::WlanConfig,
    saved_networks: &[proto::WlanNetwork],
) -> Interface {
    match wlan.mode() {
        proto::WlanMode::Ap => {
            let ap = wlan.ap.clone().unwrap_or_default();
            // AP mode serves regulatory beacons, so fall back to the
            // autodetected country.
            let country = wlan
                .country
                .clone()
                .or_else(|| wlan.autodetected_country.clone())
                .unwrap_or_else(|| DEFAULT_COUNTRY.to_string());
            let band = match ap.band() {
                proto::WlanBand::WlanBand24Ghz => Band::Ghz24,
                proto::WlanBand::WlanBand5Ghz => Band::Ghz5,
            };
            let channel_width = match ap.channel_width() {
                proto::WlanChannelWidth::WlanChannelWidth20Mhz => ChannelWidth::Mhz20,
                proto::WlanChannelWidth::WlanChannelWidth40Mhz => ChannelWidth::Mhz40,
                proto::WlanChannelWidth::WlanChannelWidth80Mhz => ChannelWidth::Mhz80,
            };
            Interface {
                name: wlan_ifname().to_string(),
                link: Link::Ap(Ap {
                    ssid: ap.ssid,
                    band,
                    psk: ap.psk,
                    channel: ap.channel,
                    channel_width,
                }),
                addr_v4: AddressV4::Static(StaticV4 {
                    addr: Ipv4Addr::new(192, 168, 30, 1),
                    prefix: 24,
                    gateway: None,
                    dns: vec![],
                    dhcp_server: Some(proto::DhcpServerConfig {
                        pool_offset: 10,
                        pool_size: 50,
                    }),
                }),
                disabled: false,
                wlan_country: country,
            }
        }
        proto::WlanMode::Station => {
            // Station mode never forces the autodetected country: the AP
            // we associate to dictates the usable channels.
            let country = wlan
                .country
                .clone()
                .unwrap_or_else(|| DEFAULT_COUNTRY.to_string());
            Interface {
                name: wlan_ifname().to_string(),
                link: Link::Station(saved_networks.iter().map(Into::into).collect()),
                addr_v4: AddressV4::Dhcp,
                disabled: false,
                wlan_country: country,
            }
        }
        proto::WlanMode::Disabled => Interface {
            name: wlan_ifname().to_string(),
            link: Link::Station(vec![]),
            addr_v4: AddressV4::None,
            disabled: true,
            wlan_country: DEFAULT_COUNTRY.to_string(),
        },
    }
}

/// The sharing mode the device can actually run given the rest of the
/// config; diverges from the configured mode when a prerequisite (wlan
/// mode, static IP, ethernet) isn't met. Runtime state, never persisted.
pub fn effective_sharing_mode(config: &proto::DeviceConfig) -> NetworkSharingMode {
    let network = config.network.clone().unwrap_or_default();
    let wlan_mode = config.wlan.as_ref().map_or(0, |w| w.mode);
    let configured = network.sharing_mode();
    let ok = match configured {
        NetworkSharingMode::None => false,
        NetworkSharingMode::EthToWifiRouter | NetworkSharingMode::EthToWifiBridge => {
            !network.disable_ethernet && wlan_mode == proto::WlanMode::Ap as i32
        }
        NetworkSharingMode::WifiToEth => {
            !network.disable_ethernet
                && wlan_mode == proto::WlanMode::Station as i32
                && network.ipv4_mode == proto::Ipv4Mode::Static as i32
        }
    };
    if ok {
        configured
    } else {
        NetworkSharingMode::None
    }
}

// ---- Generators -------------------------------------------------------------

pub const HOSTAPD_CTRL_DIR: &str = "/var/run/hostapd";
pub const WPA_SUPPLICANT_CTRL_DIR: &str = "/var/run/wpa_supplicant";

/// The precomputed WPA2 pairwise master key. SAE additionally needs the
/// original passphrase in the station config.
pub fn wpa2_psk(ssid: &[u8], passphrase: &[u8]) -> String {
    let mut buf = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(passphrase, ssid, 4096, &mut buf);
    hex::encode(buf)
}

pub fn hostapd_config(ap: &Ap, country: &str, bridged: bool) -> String {
    let mut out = String::new();

    writeln!(&mut out, "driver=nl80211").unwrap();
    writeln!(&mut out, "country_code={country}").unwrap();
    // Beacon the Country IE only for a real domain; DEFAULT_COUNTRY ("00")
    // would be advertised literally.
    if country != DEFAULT_COUNTRY {
        writeln!(&mut out, "ieee80211d=1").unwrap();
    }
    writeln!(&mut out, "ctrl_interface={HOSTAPD_CTRL_DIR}").unwrap();

    let ssid_bytes = ap.ssid.as_bytes();
    let ssid_encoded = wpa_config_encode(ssid_bytes);
    writeln!(&mut out, "ssid2=P\"{ssid_encoded}\"").unwrap();
    if ssid_encoded.contains("\\x") {
        writeln!(&mut out, "utf8_ssid=1").unwrap();
    }
    if bridged {
        writeln!(&mut out, "bridge={BRIDGE_INTERFACE}").unwrap();
    }

    writeln!(&mut out, "channel={}", ap.channel).unwrap();
    writeln!(&mut out, "wmm_enabled=1").unwrap();
    match ap.band {
        Band::Ghz24 => {
            writeln!(&mut out, "ieee80211n=1").unwrap();
            writeln!(&mut out, "hw_mode=g").unwrap();
        }
        Band::Ghz5 => {
            writeln!(&mut out, "ieee80211n=1").unwrap();
            writeln!(&mut out, "ieee80211ac=1").unwrap();

            // ht_capab/vht_capab are what the AP advertises, not what the
            // driver is asked for: hostapd never widens them from driver
            // capabilities, and refuses to start if the driver is missing
            // anything listed. So HT40 has to be spelled out to get any
            // width above 20, and nothing may be listed that rtw88 does
            // not set unconditionally (no [TX-STBC], no [SU-BEAMFORMER],
            // no [RXLDPC] — all three are chip- or path-count-gated).
            let ht40 = ap.channel_width != ChannelWidth::Mhz20;
            let mut ht_capab = String::new();
            if ht40 {
                // Both offsets, so hostapd picks whichever secondary the
                // regulatory domain allows for the primary — which ACS
                // has not chosen yet when channel = 0.
                ht_capab.push_str("[HT40+][HT40-]");
            }
            ht_capab.push_str("[SHORT-GI-20]");
            if ht40 {
                ht_capab.push_str("[SHORT-GI-40]");
            }
            ht_capab.push_str("[MAX-AMSDU-7935]");
            writeln!(&mut out, "ht_capab={ht_capab}").unwrap();

            let mut vht_capab = String::from("[MAX-MPDU-11454][RX-STBC-1][SU-BEAMFORMEE]");
            if ap.channel_width == ChannelWidth::Mhz80 {
                vht_capab.push_str("[SHORT-GI-80]");
            }
            writeln!(&mut out, "vht_capab={vht_capab}").unwrap();

            // 0 means "whatever ht_capab allows", i.e. 20 or 40. hostapd
            // derives vht_oper_centr_freq_seg0_idx from the primary
            // channel on its own, for both ACS and a fixed channel.
            let chwidth = match ap.channel_width {
                ChannelWidth::Mhz20 | ChannelWidth::Mhz40 => 0,
                ChannelWidth::Mhz80 => 1,
            };
            writeln!(&mut out, "vht_oper_chwidth={chwidth}").unwrap();
            writeln!(&mut out, "hw_mode=a").unwrap();
        }
    }

    writeln!(&mut out, "auth_algs=1").unwrap();

    if let Some(pass) = &ap.psk {
        writeln!(&mut out, "wpa=2").unwrap();
        writeln!(&mut out, "wpa_key_mgmt=WPA-PSK").unwrap();
        writeln!(
            &mut out,
            "wpa_psk={}",
            wpa2_psk(ssid_bytes, pass.as_bytes())
        )
        .unwrap();
        writeln!(&mut out, "rsn_pairwise=CCMP").unwrap();
    }

    out
}

pub fn wpa_supplicant_config(profiles: &[StationProfile], country: &str) -> String {
    let mut out = String::new();

    writeln!(&mut out, "autoscan=periodic:30").unwrap();
    writeln!(&mut out, r#"bgscan="simple:30:-70:600""#).unwrap();
    writeln!(&mut out, "ap_scan=1").unwrap();
    writeln!(&mut out, "country={country}").unwrap();
    writeln!(&mut out, "ctrl_interface={WPA_SUPPLICANT_CTRL_DIR}").unwrap();
    writeln!(&mut out, "pmf=1").unwrap();
    writeln!(&mut out, "sae_check_mfp=1").unwrap();
    writeln!(&mut out, "sae_pwe=2").unwrap();

    for profile in profiles {
        let ssid_bytes = profile.ssid.as_bytes();
        writeln!(&mut out, "\nnetwork={{").unwrap();
        writeln!(&mut out, "    ssid=P\"{}\"", wpa_config_encode(ssid_bytes)).unwrap();

        match &profile.auth {
            StationAuth::Open => {
                writeln!(&mut out, "    key_mgmt=NONE").unwrap();
            }
            StationAuth::Psk(psk) => {
                writeln!(&mut out, "    psk={}", wpa2_psk(ssid_bytes, psk.as_bytes())).unwrap();
                let sae_password = wpa_config_encode(psk.as_bytes());
                writeln!(&mut out, "    sae_password=P\"{sae_password}\"").unwrap();
                writeln!(&mut out, "    key_mgmt=WPA-PSK SAE").unwrap();
            }
            StationAuth::Eap { username, password } => {
                writeln!(&mut out, "    key_mgmt=WPA-EAP").unwrap();
                writeln!(
                    &mut out,
                    "    identity=P\"{}\"",
                    wpa_config_encode(username.as_bytes())
                )
                .unwrap();
                writeln!(
                    &mut out,
                    "    password=P\"{}\"",
                    wpa_config_encode(password.as_bytes())
                )
                .unwrap();
                writeln!(&mut out, "    eap=PEAP").unwrap();
                writeln!(&mut out, "    phase2=\"auth=MSCHAPV2\"").unwrap();
            }
        }

        writeln!(&mut out, "}}").unwrap();
    }

    out
}

/// (wan, lan) for a sharing mode that forwards traffic; None for modes
/// that don't (bridging happens at L2).
fn sharing_mode_interfaces(mode: NetworkSharingMode) -> Option<(&'static str, &'static str)> {
    match mode {
        NetworkSharingMode::EthToWifiRouter => Some((ethernet_ifname(), wlan_ifname())),
        NetworkSharingMode::WifiToEth => Some((wlan_ifname(), ethernet_ifname())),
        NetworkSharingMode::None | NetworkSharingMode::EthToWifiBridge => None,
    }
}

/// nftables ruleset for the sharing mode; empty = no table wanted.
pub fn nftables_rules(mode: NetworkSharingMode) -> String {
    let Some((wan_if, lan_if)) = sharing_mode_interfaces(mode) else {
        return String::new();
    };

    format!(
        "table ip network_sharing {{
    chain forward {{
        type filter hook forward priority 0; policy accept;
        ct state established,related accept
        iifname \"{lan_if}\" oifname \"{wan_if}\" accept
        iifname \"{wan_if}\" oifname \"{lan_if}\" drop
    }}

    chain postrouting {{
        type nat hook postrouting priority srcnat; policy accept;
        oifname \"{wan_if}\" masquerade
    }}
}}"
    )
}

pub fn networkd_config(
    interface: &Interface,
    sharing_mode: NetworkSharingMode,
    ipv6_mode: proto::Ipv6Mode,
    mdns_mode: proto::MdnsMode,
    custom_ntp: bool,
) -> String {
    let mut out = String::new();

    writeln!(&mut out, "[Match]").unwrap();
    match &interface.link {
        Link::Ap(_) => {
            writeln!(&mut out, "Type=wlan").unwrap();
            writeln!(&mut out, "WLANInterfaceType=ap").unwrap();
        }
        Link::Station(_) => {
            writeln!(&mut out, "Type=wlan").unwrap();
            writeln!(&mut out, "WLANInterfaceType=station").unwrap();
        }
        Link::Ethernet { .. } => {
            writeln!(&mut out, "Type=ether").unwrap();
        }
        Link::Bridge => {}
    }
    writeln!(&mut out, "Name={}", interface.name).unwrap();

    if interface.disabled {
        writeln!(&mut out, "\n[Link]").unwrap();
        writeln!(&mut out, "Unmanaged=yes").unwrap();
        return out;
    }

    writeln!(&mut out, "\n[Network]").unwrap();
    match &interface.link {
        Link::Ap(_) => {
            writeln!(&mut out, "ConfigureWithoutCarrier=yes").unwrap();
            writeln!(&mut out, "IgnoreCarrierLoss=3s").unwrap();
        }
        Link::Station(_) => {
            writeln!(&mut out, "IgnoreCarrierLoss=3s").unwrap();
        }
        _ => {}
    }

    // In bridge mode the address configuration lives on the bridge; the
    // enslaved physical interfaces carry none.
    let bridged = sharing_mode == NetworkSharingMode::EthToWifiBridge;
    let enslaved = bridged && interface.name != BRIDGE_INTERFACE;
    let slaac =
        !enslaved && !matches!(interface.link, Link::Ap(_)) && ipv6_mode == proto::Ipv6Mode::Slaac;
    // resolved's per-link default is off. Bridge members have no addresses;
    // publish the host only on the bridge (or the standalone physical link).
    writeln!(
        &mut out,
        "MulticastDNS={}",
        if !enslaved && mdns_mode != proto::MdnsMode::Disabled {
            "yes"
        } else {
            "no"
        }
    )
    .unwrap();
    if !enslaved {
        match &interface.addr_v4 {
            AddressV4::None => {}
            AddressV4::Dhcp => {
                writeln!(&mut out, "DHCP=ipv4").unwrap();
            }
            AddressV4::Static(v4) => {
                writeln!(&mut out, "Address={}/{}", v4.addr, v4.prefix).unwrap();
                if let Some(gateway) = v4.gateway {
                    writeln!(&mut out, "Gateway={gateway}").unwrap();
                }
                for dns in &v4.dns {
                    writeln!(&mut out, "DNS={dns}").unwrap();
                }
                if v4.dhcp_server.is_some() {
                    writeln!(&mut out, "DHCPServer=yes").unwrap();
                } else {
                    writeln!(&mut out, "DHCPServer=no").unwrap();
                }
            }
        }
    }
    if slaac {
        writeln!(&mut out, "LinkLocalAddressing=ipv6").unwrap();
        writeln!(&mut out, "IPv6AcceptRA=yes").unwrap();
    } else {
        writeln!(&mut out, "LinkLocalAddressing=no").unwrap();
        writeln!(&mut out, "IPv6AcceptRA=no").unwrap();
    }

    if bridged && (interface.name == ethernet_ifname() || interface.name == wlan_ifname()) {
        writeln!(&mut out, "Bridge={BRIDGE_INTERFACE}").unwrap();
    }

    if slaac {
        writeln!(&mut out, "\n[IPv6AcceptRA]").unwrap();
        writeln!(&mut out, "DHCPv6Client=no").unwrap();
    }

    if !bridged {
        if let AddressV4::Static(v4) = &interface.addr_v4 {
            if let Some(dhcp_server) = &v4.dhcp_server {
                writeln!(&mut out, "\n[DHCPServer]").unwrap();
                writeln!(&mut out, "PoolOffset={}", dhcp_server.pool_offset).unwrap();
                writeln!(&mut out, "PoolSize={}", dhcp_server.pool_size).unwrap();
                // Only announce ourselves as the way out when we actually
                // forward traffic.
                if sharing_mode_interfaces(sharing_mode).is_some() {
                    writeln!(&mut out, "EmitRouter=yes").unwrap();
                    writeln!(&mut out, "EmitDNS=yes").unwrap();
                } else {
                    writeln!(&mut out, "EmitDNS=no").unwrap();
                    writeln!(&mut out, "EmitRouter=no").unwrap();
                }
                writeln!(&mut out, "EmitDomain=no").unwrap();
                writeln!(&mut out, "PersistLeases=no").unwrap();
            }
        }
    }

    // Apply to every managed link, including the address-bearing bridge.
    if custom_ntp {
        writeln!(&mut out, "\n[DHCPv4]\nUseNTP=no\n\n[DHCPv6]\nUseNTP=no").unwrap();
    }

    writeln!(&mut out, "\n[Link]").unwrap();
    if let Link::Ethernet {
        mac_override: Some(mac),
    } = &interface.link
    {
        writeln!(&mut out, "MACAddress={mac}").unwrap();
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ap(band: Band, channel_width: ChannelWidth) -> Ap {
        Ap {
            ssid: "test-ssid".to_string(),
            band,
            psk: None,
            channel: 0,
            channel_width,
        }
    }

    #[test]
    fn channel_width_drives_ht_and_vht_settings() {
        // 20 MHz must not offer HT40 at all: a bare [SHORT-GI-40] or a
        // stray vht_oper_chwidth=1 would silently widen the AP.
        let cfg = hostapd_config(&ap(Band::Ghz5, ChannelWidth::Mhz20), "CN", false);
        assert!(cfg.contains("ht_capab=[SHORT-GI-20][MAX-AMSDU-7935]\n"));
        assert!(cfg.contains("vht_oper_chwidth=0\n"));
        assert!(!cfg.contains("HT40"));
        assert!(!cfg.contains("SHORT-GI-80"));

        // 40 MHz: HT40 both offsets, but still VHT "use HT" width.
        let cfg = hostapd_config(&ap(Band::Ghz5, ChannelWidth::Mhz40), "CN", false);
        assert!(cfg.contains("ht_capab=[HT40+][HT40-][SHORT-GI-20][SHORT-GI-40][MAX-AMSDU-7935]\n"));
        assert!(cfg.contains("vht_oper_chwidth=0\n"));
        assert!(!cfg.contains("SHORT-GI-80"));

        // 80 MHz needs HT40 *and* chwidth=1; either alone caps at 40.
        let cfg = hostapd_config(&ap(Band::Ghz5, ChannelWidth::Mhz80), "CN", false);
        assert!(cfg.contains("ht_capab=[HT40+][HT40-][SHORT-GI-20][SHORT-GI-40][MAX-AMSDU-7935]\n"));
        assert!(cfg.contains("vht_oper_chwidth=1\n"));
        assert!(cfg.contains("[SHORT-GI-80]"));

        // hostapd derives the 80 MHz centre itself; pinning it here would
        // desync from whatever ACS picks.
        assert!(!cfg.contains("vht_oper_centr_freq_seg0_idx"));
    }

    #[test]
    fn psk_matches_wpa_passphrase() {
        // PBKDF2-HMAC-SHA1(password123, test-ssid, 4096, 32), as
        // `wpa_passphrase` computes it.
        assert_eq!(
            wpa2_psk(b"test-ssid", b"password123"),
            "e20e7347fe0f856d5f0971b1180301b6d926dde82d119f888283939a6cf99705"
        );
    }
}
