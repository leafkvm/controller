// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! systemd-networkd's `describe_link` JSON, parsed into the wire-facing
//! `NetworkState`. Pure so the parsing host-tests against captured JSON.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use leafkvm_common::proto;
use serde::Deserialize;

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "PascalCase")]
pub struct LinkDescription {
    #[serde(default)]
    name: String,
    #[serde(default)]
    hardware_address: Vec<u8>,
    #[serde(default)]
    operational_state: Option<String>,
    #[serde(default)]
    addresses: Vec<Address>,
    #[serde(default)]
    routes: Vec<Route>,
    #[serde(default, rename = "DNS")]
    dns: Vec<Dns>,
    #[serde(default, rename = "IPv6LinkLocalAddress")]
    ipv6_link_local_address: Vec<u8>,
    #[serde(default, rename = "DHCPv4Client")]
    dhcpv4_client: Option<Dhcpv4Client>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "PascalCase")]
struct Address {
    #[serde(default)]
    family: i64,
    #[serde(default)]
    address: Vec<u8>,
    #[serde(default)]
    broadcast: Vec<u8>,
    #[serde(default)]
    prefix_length: Option<u32>,
    #[serde(default)]
    scope: i64,
    #[serde(default)]
    config_source: Option<String>,
    #[serde(default, rename = "ValidLifetimeUSec")]
    valid_lifetime_usec: Option<u64>,
    #[serde(default, rename = "PreferredLifetimeUSec")]
    preferred_lifetime_usec: Option<u64>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "PascalCase")]
struct Route {
    #[serde(default)]
    gateway: Vec<u8>,
    #[serde(default)]
    config_source: Option<String>,
    #[serde(default)]
    config_provider: Vec<u8>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "PascalCase")]
struct Dns {
    #[serde(default)]
    address: Vec<u8>,
    #[serde(default)]
    config_source: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "PascalCase")]
struct Dhcpv4Client {
    #[serde(default)]
    lease: Option<Lease>,
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "PascalCase")]
struct Lease {
    #[serde(default, rename = "LeaseTimestampUSec")]
    lease_timestamp_usec: Option<u64>,
}

fn ip_from_bytes(bytes: &[u8]) -> Option<String> {
    match bytes.len() {
        4 => Some(IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])).to_string()),
        16 => {
            let mut arr = [0u8; 16];
            arr.copy_from_slice(bytes);
            Some(IpAddr::V6(Ipv6Addr::from(arr)).to_string())
        }
        _ => None,
    }
}

fn netmask_from_prefix(prefix: u32) -> Ipv4Addr {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix.min(32))
    };
    Ipv4Addr::from(mask.to_be_bytes())
}

fn from_dhcp(source: &Option<String>) -> bool {
    source.as_deref() == Some("DHCPv4")
}

/// The scope value networkd reports for link-local addresses.
const SCOPE_LINK: i64 = 253;

const AF_INET: i64 = libc::AF_INET as i64;
const AF_INET6: i64 = libc::AF_INET6 as i64;

pub fn parse_network_state(json: &str) -> Result<proto::NetworkState, serde_json::Error> {
    let link: LinkDescription = serde_json::from_str(json)?;

    let mac_address = link
        .hardware_address
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");

    let mut ipv4 = None;
    let mut ipv6 = None;
    let mut ipv6_link_local = None;
    let mut ipv4_addresses = Vec::new();
    let mut ipv6_addresses = Vec::new();

    for addr in &link.addresses {
        let Some(addr_str) = ip_from_bytes(&addr.address) else {
            continue;
        };
        match addr.family {
            AF_INET => {
                ipv4.get_or_insert_with(|| addr_str.clone());
                ipv4_addresses.push(addr_str);
            }
            AF_INET6 => {
                if addr.scope == SCOPE_LINK {
                    ipv6_link_local.get_or_insert(addr_str);
                } else {
                    ipv6.get_or_insert_with(|| addr_str.clone());
                    let address = match addr.prefix_length {
                        Some(prefix) => format!("{addr_str}/{prefix}"),
                        None => addr_str,
                    };
                    ipv6_addresses.push(proto::Ipv6Address {
                        address,
                        valid_lifetime_usec: addr.valid_lifetime_usec,
                        preferred_lifetime_usec: addr.preferred_lifetime_usec,
                        scope: addr.scope,
                    });
                }
            }
            _ => {}
        }
    }

    if ipv6_link_local.is_none() {
        ipv6_link_local = ip_from_bytes(&link.ipv6_link_local_address);
    }

    let dhcp_lease = link
        .dhcpv4_client
        .as_ref()
        .and_then(|c| c.lease.as_ref())
        .map(|lease| {
            let dhcp_addr = link
                .addresses
                .iter()
                .find(|a| from_dhcp(&a.config_source) && a.address.len() == 4);
            let dhcp_routes: Vec<&Route> = link
                .routes
                .iter()
                .filter(|r| from_dhcp(&r.config_source))
                .collect();

            let mut routers = Vec::new();
            for route in &dhcp_routes {
                if let Some(gw) = ip_from_bytes(&route.gateway) {
                    if !routers.contains(&gw) {
                        routers.push(gw);
                    }
                }
            }

            proto::DhcpLease {
                ip: dhcp_addr
                    .and_then(|a| ip_from_bytes(&a.address))
                    .unwrap_or_default(),
                netmask: dhcp_addr
                    .and_then(|a| a.prefix_length)
                    .map(|p| netmask_from_prefix(p).to_string())
                    .unwrap_or_default(),
                broadcast: dhcp_addr
                    .and_then(|a| ip_from_bytes(&a.broadcast))
                    .unwrap_or_default(),
                lease_timestamp_usec: lease.lease_timestamp_usec.unwrap_or_default(),
                lease_expiry_usec: dhcp_addr
                    .and_then(|a| a.valid_lifetime_usec)
                    .unwrap_or_default(),
                server_id: dhcp_routes
                    .first()
                    .and_then(|r| ip_from_bytes(&r.config_provider))
                    .unwrap_or_default(),
                routers,
                dns_servers: link
                    .dns
                    .iter()
                    .filter(|d| from_dhcp(&d.config_source))
                    .filter_map(|d| ip_from_bytes(&d.address))
                    .collect(),
            }
        });

    Ok(proto::NetworkState {
        interface_name: link.name,
        mac_address,
        operational_state: link.operational_state.unwrap_or_else(|| "unknown".into()),
        ipv4,
        ipv6,
        ipv6_link_local,
        ipv4_addresses,
        ipv6_addresses,
        dhcp_lease,
    })
}
