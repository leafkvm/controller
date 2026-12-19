// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Config-backed properties (`DeviceConfig` fields and saved WLAN
//! profiles) plus their change broadcaster.

use color_eyre::eyre;
use leafkvm_common::proto::{self, property::Prop};
use tokio_util::sync::CancellationToken;

use super::{Bus, PropertySource, Registry, SetError};
use crate::config::{self, tls_files};
use crate::net::wlan_networks;

pub fn register(registry: &mut Registry) {
    for prop in CONFIG_PROPERTIES {
        registry.register(Box::new(*prop));
    }
    registry.register(Box::new(SavedWlanNetworksSource));
}

type SetFn = fn(&mut proto::DeviceConfig, Prop) -> Result<(), SetError>;

/// A property stored in a `DeviceConfig` field. `set` validates and writes
/// the field; None marks the property read-only.
#[derive(Clone, Copy)]
struct ConfigProperty {
    get: fn(&proto::DeviceConfig) -> Prop,
    set: Option<SetFn>,
}

impl PropertySource for ConfigProperty {
    fn number(&self) -> u32 {
        (self.get)(&proto::DeviceConfig::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some((self.get)(&config::read()))
    }
    fn set(&self, value: Prop) -> Result<(), SetError> {
        let set = self.set.ok_or(SetError::ReadOnly)?;
        config::edit(|config| set(config, value))
    }
}

struct SavedWlanNetworksSource;

impl PropertySource for SavedWlanNetworksSource {
    fn number(&self) -> u32 {
        Prop::SavedWlanNetworks(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        Some(Prop::SavedWlanNetworks(saved_view(&wlan_networks::list())))
    }
}

/// The credential-free wire view of the saved-profile store.
fn saved_view(networks: &[proto::WlanNetwork]) -> proto::SavedWlanNetworks {
    use proto::wlan_network::Auth;
    let networks = networks
        .iter()
        .map(|n| proto::SavedWlanNetwork {
            ssid: n.ssid.clone(),
            auth: match n.auth {
                None => proto::WlanAuth::Open,
                Some(Auth::Psk(_)) => proto::WlanAuth::Psk,
                Some(Auth::Eap(_)) => proto::WlanAuth::Eap,
            } as i32,
        })
        .collect();
    proto::SavedWlanNetworks { networks }
}

// ---- Validation helpers ----------------------------------------------------

fn mismatch() -> SetError {
    SetError::Invalid("property value has the wrong type".to_string())
}

fn invalid(reason: impl Into<String>) -> SetError {
    SetError::Invalid(reason.into())
}

/// "aa:bb:cc:dd:ee:ff" from any 6-hex-pair spelling (':' or '-').
fn canonical_mac(mac: &str) -> Result<String, SetError> {
    let pairs: Vec<&str> = mac.split([':', '-']).collect();
    let ok = pairs.len() == 6
        && pairs
            .iter()
            .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()));
    if !ok {
        return Err(invalid(format!("invalid MAC address: {mac}")));
    }
    Ok(pairs.join(":").to_ascii_lowercase())
}

/// The frontend's layout id, or empty for "client default". Only the
/// grammar is checked (see KeyboardLayout in input.proto).
fn validate_keyboard_layout(layout: &str) -> Result<(), SetError> {
    const MAX_LEN: usize = 32;
    if layout.len() > MAX_LEN {
        return Err(invalid(format!(
            "keyboard layout id longer than {MAX_LEN} bytes"
        )));
    }
    let ok = layout
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !ok {
        return Err(invalid(format!(
            "keyboard layout id {layout:?} may only contain ASCII letters, digits, '-' and '_'"
        )));
    }
    Ok(())
}

fn valid_enum<E: TryFrom<i32>>(raw: i32, what: &str) -> Result<(), SetError> {
    E::try_from(raw)
        .map(|_| ())
        .map_err(|_| invalid(format!("invalid {what}")))
}

// ---- Config-backed property table ------------------------------------------

/// Every property that lives in `DeviceConfig`. `config::init` guarantees
/// the fields are present, so the getters' `unwrap_or_default` never hits.
static CONFIG_PROPERTIES: &[ConfigProperty] = &[
    ConfigProperty {
        get: |c| Prop::NetworkConfig(c.network.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::NetworkConfig(mut v) = v else { return Err(mismatch()) };
            valid_enum::<proto::Ipv4Mode>(v.ipv4_mode, "ipv4_mode")?;
            valid_enum::<proto::Ipv6Mode>(v.ipv6_mode, "ipv6_mode")?;
            valid_enum::<proto::NetworkSharingMode>(v.sharing_mode, "sharing mode")?;
            valid_enum::<proto::MdnsMode>(v.mdns_mode, "mDNS mode")?;
            if v.ipv4_mode == proto::Ipv4Mode::Static as i32 {
                let Some(v4) = &v.ipv4_static else {
                    return Err(invalid("static ipv4 mode requires ipv4_static"));
                };
                crate::net::generate::validate_ipv4_static(v4).map_err(invalid)?;
            }
            if let Some(mac) = &mut v.mac_override {
                *mac = canonical_mac(mac)?;
            }
            v.ntp_servers = crate::net::ntp::sanitize_servers(&v.ntp_servers);
            c.network = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::WakeOnLanDevices(c.wake_on_lan_devices.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::WakeOnLanDevices(mut v) = v else { return Err(mismatch()) };
            for device in &mut v.devices {
                device.mac_address = canonical_mac(&device.mac_address)?;
            }
            c.wake_on_lan_devices = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::WlanConfig(c.wlan.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::WlanConfig(mut v) = v else { return Err(mismatch()) };
            valid_enum::<proto::WlanMode>(v.mode, "wlan mode")?;
            let Some(ap) = &v.ap else {
                return Err(invalid("missing AP configuration"));
            };
            valid_enum::<proto::WlanBand>(ap.band, "band")?;
            valid_enum::<proto::WlanChannelWidth>(ap.channel_width, "channel width")?;
            if ap.ssid.is_empty() || ap.ssid.len() > 32 {
                return Err(invalid("AP SSID must be 1..=32 bytes"));
            }
            if let Some(psk) = &ap.psk {
                if psk.len() < 8 || psk.len() > 63 {
                    return Err(invalid("AP passphrase must be 8..=63 bytes"));
                }
            }
            if let Some(country) = &mut v.country {
                if country.len() != 2 || !country.chars().all(|c| c.is_ascii_alphabetic()) {
                    return Err(invalid("country must be an ISO 3166-1 alpha-2 code"));
                }
                *country = country.to_ascii_uppercase();
            }
            // autodetected_country is read-only; keep the stored value.
            v.autodetected_country = c.wlan.as_ref().and_then(|w| w.autodetected_country.clone());
            c.wlan = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| {
            Prop::Language(
                c.system
                    .as_ref()
                    .and_then(|s| s.language.clone())
                    .unwrap_or_default(),
            )
        },
        set: Some(|c, v| {
            let Prop::Language(v) = v else { return Err(mismatch()) };
            c.system.get_or_insert_default().language = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::DisplaySettings(c.display_settings.unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::DisplaySettings(v) = v else { return Err(mismatch()) };
            valid_enum::<proto::Rotation>(v.rotate, "rotation")?;
            if !(1..=255).contains(&v.max_brightness) {
                return Err(invalid("max_brightness must be 1..=255"));
            }
            if v.dim_after_secs < 0 || v.off_after_secs < 0 {
                return Err(invalid("negative display timeout"));
            }
            c.display_settings = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::TlsConfig(c.tls.unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::TlsConfig(v) = v else { return Err(mismatch()) };
            valid_enum::<proto::TlsMode>(v.mode, "TLS mode")?;
            if v.mode == proto::TlsMode::Custom as i32 && !tls_files::present() {
                return Err(invalid(
                    "no custom certificate stored; use set_tls_certificate first",
                ));
            }
            c.tls = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        // Presence only — the hashes never leave the config store. Keys
        // that name no tier this build knows are unusable for login
        // (check_password never consults them), so they are not listed.
        get: |c| {
            let passwords = c.system.as_ref().and_then(|s| s.passwords.as_ref());
            let tiers_with_password = crate::auth::Tier::ALL
                .iter()
                .map(|tier| tier.to_string())
                .filter(|name| passwords.is_some_and(|p| p.bcrypt_hashes.contains_key(name)))
                .collect();
            Prop::AuthPasswordsState(proto::AuthPasswordsState {
                tiers_with_password,
            })
        },
        set: None,
    },
    ConfigProperty {
        get: |c| {
            Prop::AuthLoginState(proto::AuthLoginState {
                no_method_enabled: crate::auth::sign_in_of(c).none_enabled(),
            })
        },
        set: None,
    },
    ConfigProperty {
        get: |c| {
            Prop::TimezoneConfig(
                c.system
                    .as_ref()
                    .and_then(|s| s.timezone.clone())
                    .unwrap_or_default(),
            )
        },
        // Unset is a state of its own (UTC, and "not configured yet" to the
        // frontend), so an empty string is refused rather than normalized.
        set: Some(|c, v| {
            let Prop::TimezoneConfig(v) = v else { return Err(mismatch()) };
            if let Some(name) = &v.timezone {
                crate::sys::tz::validate(name).map_err(invalid)?;
            }
            c.system.get_or_insert_default().timezone = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| {
            Prop::AdditionalWebrtcEndpoint(c.additional_webrtc_endpoint.clone().unwrap_or_default())
        },
        set: Some(|c, v| {
            let Prop::AdditionalWebrtcEndpoint(v) = v else { return Err(mismatch()) };
            c.additional_webrtc_endpoint = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::EncoderConfig(c.encoder.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::EncoderConfig(v) = v else { return Err(mismatch()) };
            valid_enum::<proto::EncoderMode>(v.mode, "encoder mode")?;
            valid_enum::<proto::EncoderCodec>(v.codec, "encoder codec")?;
            let bounds = config::BITRATE_KBPS;
            if !bounds.contains(&v.bitrate_kbps) {
                return Err(invalid(format!(
                    "bitrate_kbps must be {}..={}",
                    bounds.start(),
                    bounds.end()
                )));
            }
            c.encoder = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::EdidConfig(c.edid.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::EdidConfig(v) = v else { return Err(mismatch()) };
            if proto::VideoInputMode::try_from(v.mode).is_err() {
                return Err(invalid("unknown video input mode"));
            }
            // Stored as requested, so the property always shows the user's
            // choice; an entry that cannot be applied presents no EDID (the
            // apply task). An empty path keeps the stored one (a write that
            // only changes the mode).
            let edid = c.edid.get_or_insert_default();
            edid.mode = v.mode;
            if !v.hdmi.is_empty() {
                edid.hdmi = v.hdmi;
            }
            if !v.vga.is_empty() {
                edid.vga = v.vga;
            }
            Ok(())
        }),
    },
    ConfigProperty {
        // The guest layout id (see input.proto): grammar only, no
        // membership check. Typing (input/layouts.rs) reports an id it has
        // no table for when a macro uses it.
        get: |c| Prop::KeyboardLayout(c.keyboard_layout.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::KeyboardLayout(v) = v else { return Err(mismatch()) };
            validate_keyboard_layout(&v.layout)?;
            c.keyboard_layout = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::Jiggler(c.jiggler.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::Jiggler(v) = v else { return Err(mismatch()) };
            if v.jitter_percentage > 100 {
                return Err(invalid("jitter_percentage must be 0..=100"));
            }
            // An unparsable schedule would otherwise be accepted here and
            // only warn in the jiggler task. Empty is fine while disabled
            // (the unconfigured default).
            if !v.schedule_crontab.is_empty() || v.enabled {
                if let Err(e) = v.schedule_crontab.parse::<cron::Schedule>() {
                    return Err(invalid(format!(
                        "invalid schedule_crontab (expected a 6-field cron expression): {e}"
                    )));
                }
            }
            c.jiggler = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        get: |c| Prop::UsbConfig(c.usb.clone().unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::UsbConfig(v) = v else { return Err(mismatch()) };
            if v.vendor_id > 0xFFFF || v.product_id > 0xFFFF {
                return Err(invalid("USB IDs must be 16-bit"));
            }
            // Applying it rebuilds the gadget, which yanks the disk from
            // under the target.
            if c.usb.as_ref() != Some(&v) && crate::storage::writable_busy() {
                return Err(invalid(
                    "the target is using the read-write disk; eject it before changing \
                     the USB configuration",
                ));
            }
            c.usb = Some(v);
            Ok(())
        }),
    },
    ConfigProperty {
        // Read by the token routes on every request (auth::sign_in).
        get: |c| Prop::AuthSettings(c.auth_settings.unwrap_or_default()),
        set: Some(|c, v| {
            let Prop::AuthSettings(v) = v else { return Err(mismatch()) };
            crate::auth::check_auth_settings(c, &v).map_err(|e| invalid(e.0))?;
            let closing = c.auth_settings.is_some_and(|a| a.open_access) && !v.open_access;
            c.auth_settings = Some(v);
            // Turned off: whoever got in through it is out again.
            if closing {
                crate::auth::revoke_open_access_tokens();
            }
            Ok(())
        }),
    },
];

// ---- Change broadcasting ---------------------------------------------------

/// Supervisor task: watch the config and wlan-network stores and broadcast
/// a property_update for every property whose wire value changed.
pub async fn broadcast_changes(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut config_rx = config::subscribe();
    let mut wlan_rx = wlan_networks::subscribe();
    let mut prev_config = config_rx.borrow().clone();
    let mut prev_saved = saved_view(&wlan_rx.borrow());

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            res = config_rx.changed() => {
                if res.is_err() {
                    return Ok(());
                }
                let current = config_rx.borrow_and_update().clone();
                for prop in CONFIG_PROPERTIES {
                    let new = (prop.get)(&current);
                    if (prop.get)(&prev_config) != new {
                        bus.property(new);
                    }
                }
                prev_config = current;
            }
            res = wlan_rx.changed() => {
                if res.is_err() {
                    return Ok(());
                }
                let current = saved_view(&wlan_rx.borrow_and_update());
                if current != prev_saved {
                    bus.property(Prop::SavedWlanNetworks(current.clone()));
                    prev_saved = current;
                }
            }
        }
    }
}
