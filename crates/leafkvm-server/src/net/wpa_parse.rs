// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Parsers for wpa_supplicant control-interface responses and unsolicited
//! events. Pure text -> struct; the socket lives in `wpa_ctrl`.

use std::collections::HashMap;

use color_eyre::eyre;
use leafkvm_common::proto;
use serde::{
    de::{DeserializeOwned, IntoDeserializer as _},
    Deserialize,
};

use super::wpa_printf::{deserialize_wpa_config_string, wpa_config_decode};

fn number_from_string<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let s = String::deserialize(deserializer)?;
    s.parse().map_err(serde::de::Error::custom)
}

#[derive(Deserialize, Debug)]
pub struct StatusResponse {
    #[serde(default, deserialize_with = "deserialize_wpa_config_string")]
    pub ssid: String,
    #[serde(default, deserialize_with = "number_from_string")]
    pub freq: u32,
    pub wpa_state: String,
}

#[derive(Deserialize, Debug, PartialEq, Eq, Clone)]
#[serde(rename_all = "UPPERCASE")]
pub struct SignalPollResponse {
    #[serde(deserialize_with = "number_from_string")]
    pub rssi: i32,
    #[serde(rename = "LINKSPEED", deserialize_with = "number_from_string")]
    pub link_speed: u32,
    #[serde(deserialize_with = "number_from_string")]
    pub frequency: u32,
}

fn parse_kv_pairs(input: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in input.lines() {
        if let Some((name, value)) = line.split_once('=') {
            if !name.is_empty() {
                map.insert(name.to_string(), value.to_string());
            }
        }
    }
    map
}

pub(crate) fn parse_response<R: DeserializeOwned>(input: &[u8]) -> eyre::Result<R> {
    let resp_str = String::from_utf8_lossy(input);
    let map: serde::de::value::MapDeserializer<'_, _, serde::de::value::Error> =
        parse_kv_pairs(&resp_str).into_deserializer();
    R::deserialize(map).map_err(eyre::Error::from)
}

// ---- SCAN_RESULTS -----------------------------------------------------------

#[derive(Debug, PartialEq, Clone)]
pub struct WifiScanEntry {
    pub bssid: String,
    pub frequency: u32,
    pub signal_level: i16,
    pub flags: Vec<String>,
    pub ssid: String,
}

/// Parse SCAN_RESULTS output: a header line, then one tab-separated entry
/// per BSS. Malformed lines are skipped.
pub fn parse_wifi_scan_data(data: &str) -> Vec<WifiScanEntry> {
    let mut entries = Vec::new();

    for line in data.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("bssid / frequency") {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        // BSSID, frequency, signal, flags; SSID is optional (hidden APs).
        if parts.len() < 4 {
            continue;
        }
        let (Ok(frequency), Ok(signal_level)) = (parts[1].parse(), parts[2].parse()) else {
            tracing::warn!("skipping malformed scan result line: {line:?}");
            continue;
        };

        let flags_str = parts[3];
        let mut flags = Vec::new();
        if let Some(inner) = flags_str
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
        {
            if !inner.is_empty() {
                flags = inner.split("][").map(String::from).collect();
            }
        }

        // Hidden APs either omit the SSID or send a run of NUL bytes.
        let ssid = match parts.get(4).map(|s| wpa_config_decode(s)) {
            Some(raw) if raw.iter().any(|&b| b != 0) => String::from_utf8_lossy(&raw).to_string(),
            _ => String::new(),
        };

        entries.push(WifiScanEntry {
            bssid: parts[0].to_string(),
            frequency,
            signal_level,
            flags,
            ssid,
        });
    }

    entries
}

/// Weaker networks are too weak to be worth listing...
const LIST_MIN_SIGNAL_DBM: i32 = -80;
/// ...but one already listed stays down to here, so that a network around
/// the limit does not come and go with every scan.
const LIST_KEEP_SIGNAL_DBM: i32 = -85;

/// Fold raw scan entries into the per-SSID wire view: strongest signal,
/// bands seen, auth type, saved flag. The current network and saved ones
/// are listed however weak they are; `listed` is the previous result.
pub fn aggregate_scan_results(
    entries: &[WifiScanEntry],
    saved_ssids: &[String],
    current_ssid: Option<&str>,
    listed: &[proto::WlanSsid],
) -> Vec<proto::WlanSsid> {
    use std::collections::BTreeMap;

    let mut by_ssid: BTreeMap<&str, Vec<&WifiScanEntry>> = BTreeMap::new();
    for entry in entries {
        if !entry.ssid.is_empty() {
            by_ssid.entry(&entry.ssid).or_default().push(entry);
        }
    }

    let mut out: Vec<proto::WlanSsid> = by_ssid
        .into_iter()
        .map(|(ssid, group)| {
            let any_flag = |needle: &str| {
                group
                    .iter()
                    .any(|e| e.flags.iter().any(|f| f.contains(needle)))
            };
            let auth = if any_flag("EAP") {
                proto::WlanAuth::Eap
            } else if any_flag("PSK") || any_flag("SAE") {
                proto::WlanAuth::Psk
            } else {
                proto::WlanAuth::Open
            };
            proto::WlanSsid {
                ssid: ssid.to_string(),
                signal_level: group.iter().map(|e| e.signal_level as i32).max().unwrap(),
                saved: saved_ssids.iter().any(|s| s == ssid),
                auth: auth as i32,
                a_band: group.iter().any(|e| e.frequency > 5000),
                g_band: group.iter().any(|e| e.frequency < 3000),
            }
        })
        .collect();
    out.retain(|s| {
        s.saved
            || current_ssid == Some(s.ssid.as_str())
            || s.signal_level >= LIST_MIN_SIGNAL_DBM
            || (s.signal_level >= LIST_KEEP_SIGNAL_DBM && listed.iter().any(|l| l.ssid == s.ssid))
    });
    out.sort_by_key(|s| -s.signal_level);
    out
}

// ---- BSS --------------------------------------------------------------------

/// Parsed output of the BSS command (print_bss_info in ctrl_iface.c). Only
/// the fields country autodetection needs.
#[derive(Debug, PartialEq, Clone, Deserialize, Default)]
pub struct BssInfo {
    #[serde(default)]
    pub bssid: String,
    /// Information Elements, hex-encoded.
    #[serde(default)]
    pub ie: String,
}

pub fn parse_bss_info(input: &[u8]) -> eyre::Result<BssInfo> {
    parse_response(input)
}

impl BssInfo {
    /// The alpha-2 code from the Country Information Element (id 7), if
    /// the beacon carries one.
    pub fn country_code(&self) -> Option<String> {
        let ie_bytes = hex::decode(&self.ie).ok()?;
        let mut i = 0;
        while i + 1 < ie_bytes.len() {
            let id = ie_bytes[i];
            let len = ie_bytes[i + 1] as usize;
            if i + 2 + len > ie_bytes.len() {
                break; // malformed IE
            }
            if id == 7 && len >= 3 {
                return Some(String::from_utf8_lossy(&ie_bytes[i + 2..i + 4]).to_string());
            }
            i += 2 + len;
        }
        None
    }
}

// ---- LIST_NETWORKS ----------------------------------------------------------

#[derive(Debug, PartialEq, Clone)]
pub struct NetworkEntry {
    pub network_id: i32,
    pub ssid: String,
}

/// Parse LIST_NETWORKS output: a header line, then tab-separated
/// id / ssid / bssid / flags entries.
pub fn parse_network_list(data: &str) -> Vec<NetworkEntry> {
    let mut networks = Vec::new();
    for line in data.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("network id / ssid") {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let Ok(network_id) = parts[0].parse() else {
            continue;
        };
        networks.push(NetworkEntry {
            network_id,
            ssid: String::from_utf8_lossy(&wpa_config_decode(parts[1])).to_string(),
        });
    }
    networks
}

// ---- Unsolicited events -----------------------------------------------------

/// Parse one unsolicited control-interface line (already stripped of the
/// `<3>` priority prefix by the caller or not — both accepted) into the
/// wire event. Returns None for event types clients don't care about.
pub fn parse_wpa_event(line: &str) -> Option<proto::wpa_event::Event> {
    use proto::wpa_event::{Event, ScanResults, ScanStarted, SsidDisabled, StateChange};

    let line = line
        .trim()
        .split_once('>')
        .map_or(line, |(_prefix, msg)| msg);

    if line.starts_with("CTRL-EVENT-SCAN-STARTED") {
        return Some(Event::ScanStarted(ScanStarted {}));
    }
    if line.starts_with("CTRL-EVENT-SCAN-RESULTS") {
        return Some(Event::ScanResults(ScanResults {}));
    }

    // `id=9 ssid="my net" auth_failures=1 duration=10 reason=WRONG_KEY`
    // The ssid is a quoted printf-encoded string and may contain spaces.
    if let Some(rest) = line.strip_prefix("CTRL-EVENT-SSID-TEMP-DISABLED") {
        let ssid = quoted_field(rest, "ssid=\"")?;
        let reason = rest
            .split_whitespace()
            .find_map(|part| part.strip_prefix("reason="))?;
        return Some(Event::SsidDisabled(SsidDisabled {
            ssid: String::from_utf8_lossy(&wpa_config_decode(&ssid)).to_string(),
            reason: reason.to_string(),
        }));
    }

    // `id=2 state=DISCONNECTED BSSID=d6:af:26:69:4a:b0 SSID=my net`
    // SSID is the final field (unquoted, printf-encoded, spaces preserved).
    // " SSID=" with the leading space: "BSSID=" contains "SSID=".
    if let Some(rest) = line.strip_prefix("CTRL-EVENT-STATE-CHANGE ") {
        let (head, ssid) = rest.split_once(" SSID=")?;
        let field = |key: &str| {
            head.split_whitespace()
                .find_map(|part| part.strip_prefix(key))
        };
        return Some(Event::StateChange(StateChange {
            bssid: field("BSSID=")?.to_string(),
            ssid: String::from_utf8_lossy(&wpa_config_decode(ssid)).to_string(),
            state: field("state=")?.to_string(),
        }));
    }

    None
}

/// `<3>CTRL-EVENT-SCAN-FAILED ret=-16 retry=1`: the scan did not start.
/// Server-internal: clients only see `wlan_scan_state.scanning` drop.
pub fn is_scan_failed(line: &str) -> bool {
    line.split_once('>')
        .is_some_and(|(_, rest)| rest.starts_with("CTRL-EVENT-SCAN-FAILED"))
}

/// The contents of the first `prefix`-introduced double-quoted field in
/// `input`, stopping at the first unescaped closing quote.
fn quoted_field(input: &str, prefix: &str) -> Option<String> {
    let (_, rest) = input.split_once(prefix)?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push('\\');
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_results_with_hidden_and_spaced_ssids() {
        let data = "bssid / frequency / signal level / flags / ssid\n\
                    aa:bb:cc:dd:ee:ff\t5260\t-51\t[WPA2-PSK-CCMP][ESS]\tMy Net\n\
                    11:22:33:44:55:66\t2412\t-70\t[ESS]\n\
                    aa:bb:cc:dd:ee:00\t2437\t-60\t[WPA2-PSK-CCMP][ESS]\tMy Net\n\
                    72:06:c3:45:18:88\t5180\t-57\t[WPA2-PSK-CCMP][ESS]\t\\x00\\x00\\x00\\x00\n";
        let entries = parse_wifi_scan_data(data);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[3].ssid, "");
        assert_eq!(entries[0].ssid, "My Net");
        assert_eq!(entries[0].flags, vec!["WPA2-PSK-CCMP", "ESS"]);
        assert_eq!(entries[1].ssid, "");

        let agg = aggregate_scan_results(&entries, &["My Net".to_string()], None, &[]);
        assert_eq!(agg.len(), 1);
        assert_eq!(agg[0].signal_level, -51);
        assert!(agg[0].saved && agg[0].a_band && agg[0].g_band);
        assert_eq!(agg[0].auth, proto::WlanAuth::Psk as i32);
    }

    #[test]
    fn weak_networks_are_hidden_with_hysteresis() {
        let entry = |ssid: &str, signal_level| WifiScanEntry {
            bssid: String::new(),
            frequency: 2412,
            signal_level,
            flags: Vec::new(),
            ssid: ssid.to_string(),
        };
        let entries = [
            entry("strong", -80),
            entry("border", -85),
            entry("gone", -86),
            entry("saved", -90),
            entry("current", -90),
        ];
        let names = |list: &[proto::WlanSsid]| {
            let mut names: Vec<String> = list.iter().map(|s| s.ssid.clone()).collect();
            names.sort();
            names
        };
        let saved = ["saved".to_string()];

        // Not listed before: needs the higher limit.
        let first = aggregate_scan_results(&entries, &saved, Some("current"), &[]);
        assert_eq!(names(&first), ["current", "saved", "strong"]);

        // Listed before: stays down to the lower limit.
        let listed: Vec<proto::WlanSsid> = ["border", "gone"]
            .iter()
            .map(|ssid| proto::WlanSsid {
                ssid: ssid.to_string(),
                ..Default::default()
            })
            .collect();
        let next = aggregate_scan_results(&entries, &saved, None, &listed);
        assert_eq!(names(&next), ["border", "saved", "strong"]);
    }
}
