// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Persisted device configuration.
//!
//! One `DeviceConfig` protobuf message (`config.proto`), stored as
//! ProtoJSON at `<config-dir>/config.json`. The file may be missing or
//! sparse — that is how a freshly flashed device comes up — so every
//! absent field is filled with its computed default at load, and the rest
//! of the process can rely on every field being present.
//!
//! The names derived from the device ID (hostname, AP SSID, USB serial)
//! are the exception on disk: while they are this board's defaults they
//! are not stored (see [`normalize_device_names`]), so a config card moved
//! to another board takes that board's names.
//!
//! The store is process-wide (a `OnceLock` around a watch channel): there
//! is exactly one config per process. `edit` persists before observers see
//! the new value; changes are broadcast to clients by the property system,
//! which watches this store.

use std::io::Write as _;
use std::ops::RangeInclusive;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use color_eyre::eyre::{self, WrapErr as _};
use leafkvm_common::proto::{self, DeviceConfig};

pub mod device;
pub mod tls_files;

const CONFIG_FILE: &str = "config.json";
const TOKENS_FILE: &str = "tokens.jsonl";
const TLS_CERT_FILE: &str = "tls_cert.pem";
const TLS_KEY_FILE: &str = "tls_key.pem";
const TLS_SELF_SIGNED_CERT_FILE: &str = "tls_self_signed_cert.pem";
const TLS_SELF_SIGNED_KEY_FILE: &str = "tls_self_signed_key.pem";
const WLAN_NETWORKS_DIR: &str = "wlan-networks";
const HTTP_MEDIA_HISTORY_FILE: &str = "http-media-history.json";

struct Store {
    tx: tokio::sync::watch::Sender<DeviceConfig>,
    dir: PathBuf,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn store() -> &'static Store {
    STORE
        .get()
        .expect("config::init must be called before the config store is used")
}

/// Load `<dir>/config.json` and install it as the process-wide store,
/// creating the directory if needed. Must be called once, before any other
/// function in this module.
pub fn init(dir: PathBuf) -> eyre::Result<()> {
    std::fs::create_dir_all(&dir)
        .wrap_err_with(|| format!("failed to create config dir {}", dir.display()))?;

    let path = dir.join(CONFIG_FILE);
    let mut config = match std::fs::read_to_string(&path) {
        Ok(json) => serde_json::from_str(&json)
            .wrap_err_with(|| format!("failed to parse {}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DeviceConfig::default(),
        Err(e) => return Err(e).wrap_err_with(|| format!("failed to read {}", path.display())),
    };
    let parsed = config.clone();
    fill_defaults(&mut config);
    // Persist filled-in defaults right away so generated ones (AP
    // passphrase) are stable across boots.
    let stored = to_disk(&config);
    if stored != parsed {
        let json = serde_json::to_string_pretty(&stored).expect("DeviceConfig serializes");
        atomic_write(&path, json.as_bytes())
            .wrap_err_with(|| format!("failed to write {}", path.display()))?;
    }

    let store = Store {
        tx: tokio::sync::watch::channel(config).0,
        dir,
    };
    if STORE.set(store).is_err() {
        return Err(eyre::eyre!("config::init called twice"));
    }
    Ok(())
}

pub fn tokens_path() -> PathBuf {
    store().dir.join(TOKENS_FILE)
}

/// The symlink `/etc/localtime` points at (rootfs overlay); `sys::tz`
/// repoints it at the configured zone's TZif file.
pub fn localtime_link_path() -> PathBuf {
    store().dir.join("localtime")
}

pub fn tls_cert_path() -> PathBuf {
    store().dir.join(TLS_CERT_FILE)
}

pub fn tls_key_path() -> PathBuf {
    store().dir.join(TLS_KEY_FILE)
}

/// The generated self-signed pair, kept apart from the uploaded one so
/// switching TLS mode back and forth never destroys either.
pub fn tls_self_signed_cert_path() -> PathBuf {
    store().dir.join(TLS_SELF_SIGNED_CERT_FILE)
}

pub fn tls_self_signed_key_path() -> PathBuf {
    store().dir.join(TLS_SELF_SIGNED_KEY_FILE)
}

pub fn wlan_networks_dir() -> PathBuf {
    store().dir.join(WLAN_NETWORKS_DIR)
}

/// Recently mounted HTTP image URLs (`storage::http_history`), kept
/// apart from config.json.
pub fn http_media_history_path() -> PathBuf {
    store().dir.join(HTTP_MEDIA_HISTORY_FILE)
}

/// Borrow the current config.
///
/// The returned guard holds a read lock on the underlying watch channel,
/// so do not call [`edit`] while one is alive — that deadlocks.
pub fn read() -> tokio::sync::watch::Ref<'static, DeviceConfig> {
    store().tx.borrow()
}

/// Mutate the config, persist it to disk, and notify watchers.
///
/// The write happens inside the watch channel's modify closure so no
/// observer can see a value that isn't on disk yet. A failed write is
/// logged rather than propagated: the in-memory value has already changed
/// and the caller's operation has effectively succeeded.
pub fn edit<F, T>(f: F) -> T
where
    F: FnOnce(&mut DeviceConfig) -> T,
{
    let store = store();
    let mut res = None;
    store.tx.send_modify(|config| {
        res = Some(f(config));
        normalize_device_names(config);
        let json = serde_json::to_string_pretty(&to_disk(config)).expect("DeviceConfig serializes");
        if let Err(e) = atomic_write(&store.dir.join(CONFIG_FILE), json.as_bytes()) {
            tracing::error!("failed to write config file: {e}");
        }
    });
    res.unwrap()
}

pub fn subscribe() -> tokio::sync::watch::Receiver<DeviceConfig> {
    store().tx.subscribe()
}

/// Write via temp file + rename so a power cut never leaves a truncated
/// file, fsyncing both the file and its directory. Files are created 0600:
/// everything under the config dir may hold secrets, and so does every
/// file elsewhere that has reached for this (`authorized_keys`).
pub(crate) fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// Append one line to a line-oriented file, creating it 0600 if absent and
/// fsyncing the file and its directory. One `write` of one short line to an
/// O_APPEND fd is not torn by concurrent writers, but a power cut mid-write
/// still can leave a partial last line — readers of these files skip lines
/// they cannot parse.
pub(crate) fn append_line(path: &Path, line: &str) -> std::io::Result<()> {
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(format!("{line}\n").as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

// ---- Defaults --------------------------------------------------------------

const DEFAULT_PROD_SERVER_URL: &str = "https://leafkvm-api.t123yh.xyz/api/";

pub fn default_hostname() -> String {
    format!("leafkvm-{}", &device::device_id()[..4])
}

pub fn hostname(network: Option<&proto::NetworkConfig>) -> String {
    network
        .and_then(|network| network.hostname.clone())
        .unwrap_or_else(default_hostname)
}

fn default_ap_ssid() -> String {
    format!("LeafKVM-{}", device::device_id()[..4].to_ascii_uppercase())
}

fn default_usb_serial() -> String {
    device::device_id().to_string()
}

/// Bring the names derived from the device ID into their in-memory form:
///   - hostname: unset while it is this board's default (readers go
///     through [`hostname`]);
///   - AP SSID and USB serial: always present, an empty one is this
///     board's default.
///
/// Together with [`to_disk`] this keeps a name out of the file until the
/// user picks one of their own.
fn normalize_device_names(config: &mut DeviceConfig) {
    if let Some(network) = &mut config.network {
        network
            .hostname
            .take_if(|name| name.is_empty() || *name == default_hostname());
    }
    if let Some(ap) = config.wlan.as_mut().and_then(|wlan| wlan.ap.as_mut()) {
        if ap.ssid.is_empty() {
            ap.ssid = default_ap_ssid();
        }
    }
    if let Some(usb) = &mut config.usb {
        if usb.serial_number.is_empty() {
            usb.serial_number = default_usb_serial();
        }
    }
}

/// The config as stored: AP SSID and USB serial are left empty while they
/// are this board's defaults. Clients write whole messages back, so the
/// default cannot be told from a choice by who wrote it — only by value.
fn to_disk(config: &DeviceConfig) -> DeviceConfig {
    let mut stored = config.clone();
    if let Some(ap) = stored.wlan.as_mut().and_then(|wlan| wlan.ap.as_mut()) {
        if ap.ssid == default_ap_ssid() {
            ap.ssid.clear();
        }
    }
    if let Some(usb) = &mut stored.usb {
        if usb.serial_number == default_usb_serial() {
            usb.serial_number.clear();
        }
    }
    stored
}

fn default_ap_config() -> proto::ApConfig {
    // No 0/1/l/o/w in the charset: unambiguous to read off a label.
    let charset = "23456789abcdefghjkmnpqrstuvxyz";
    proto::ApConfig {
        ssid: default_ap_ssid(),
        band: proto::WlanBand::WlanBand5Ghz as i32,
        psk: Some(leafkvm_common::utils::random_string(8, charset)),
        channel: 0,
        channel_width: proto::WlanChannelWidth::WlanChannelWidth20Mhz as i32,
    }
}

/// File-store paths of the firmware-seeded EDID defaults. They live here
/// because the config owns the defaults and every build (video or not) fills
/// `edid_config` with them. Only a fresh config gets them: a selection whose
/// entry is later deleted or unusable stays as it is and presents no EDID.
pub const DEFAULT_HDMI_EDID_PATH: &str = "edid/builtin/LeafKVM Default.json";
pub const DEFAULT_VGA_EDID_PATH: &str = "edid/builtin/LeafKVM VGA.hex";

pub const BITRATE_KBPS: RangeInclusive<u32> = 100..=120_000;

pub fn default_encoder_config() -> proto::EncoderConfig {
    proto::EncoderConfig {
        mode: proto::EncoderMode::BestExperience as i32,
        codec: proto::EncoderCodec::Auto as i32,
        bitrate_kbps: 20_000,
        chroma444: false,
    }
}

/// Whether `encoder` runs in BEST_EXPERIENCE (BWE-driven bitrate, GDR,
/// Chroma444 allowed) rather than MINIMAL_BANDWIDTH. Unknown modes count
/// as BEST_EXPERIENCE, the default.
pub fn best_experience(encoder: &proto::EncoderConfig) -> bool {
    proto::EncoderMode::try_from(encoder.mode) != Ok(proto::EncoderMode::MinimalBandwidth)
}

fn fill_defaults(config: &mut DeviceConfig) {
    let system = config.system.get_or_insert_default();
    system.language.get_or_insert_default();
    system.timezone.get_or_insert_default();
    system.passwords.get_or_insert_default();
    if system.prod_server_url.is_empty() {
        system.prod_server_url = DEFAULT_PROD_SERVER_URL.to_string();
    }

    // hostname unset (this board's default), ipv4_mode DHCP, sharing_mode NONE
    config.network.get_or_insert_default();
    config.wake_on_lan_devices.get_or_insert_default();

    config.wlan.get_or_insert_with(|| proto::WlanConfig {
        ap: Some(default_ap_config()),
        ..Default::default() // mode STATION
    });

    config
        .display_settings
        .get_or_insert(proto::DisplaySettings {
            max_brightness: 255,
            dim_after_secs: 120,
            off_after_secs: 0,
            rotate: proto::Rotation::R270 as i32,
            wake_on_activity: true,
        });
    config.tls.get_or_insert(proto::TlsConfig {
        mode: proto::TlsMode::SelfSigned as i32,
    });
    config.additional_webrtc_endpoint.get_or_insert_default();

    config.encoder.get_or_insert_with(default_encoder_config);
    let edid = config.edid.get_or_insert_default();
    if edid.hdmi.is_empty() {
        edid.hdmi = DEFAULT_HDMI_EDID_PATH.to_string();
    }
    if edid.vga.is_empty() {
        edid.vga = DEFAULT_VGA_EDID_PATH.to_string();
    }

    config.keyboard_layout.get_or_insert_default();
    config.jiggler.get_or_insert_with(|| proto::Jiggler {
        enabled: false,
        inactivity_limit_seconds: 60,
        jitter_percentage: 25,
        schedule_crontab: "0 * * * * *".to_string(),
    });

    let usb = config.usb.get_or_insert_with(|| proto::UsbConfig {
        absolute_mouse: true,
        relative_mouse: true,
        keyboard: true,
        mass_storage: false,
        vendor_id: 0x1d6b,
        product_id: 0x0104,
        serial_number: default_usb_serial(),
        manufacturer: "LeafKVM".to_string(),
        product: "USB Device".to_string(),
        gamepad: Some(true),
    });
    usb.gamepad.get_or_insert(true);

    normalize_device_names(config);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(config: &DeviceConfig) -> (Option<String>, String, String) {
        (
            config.network.as_ref().unwrap().hostname.clone(),
            config
                .wlan
                .as_ref()
                .unwrap()
                .ap
                .as_ref()
                .unwrap()
                .ssid
                .clone(),
            config.usb.as_ref().unwrap().serial_number.clone(),
        )
    }

    #[test]
    fn default_device_names_stay_out_of_the_file() {
        let mut config = DeviceConfig::default();
        fill_defaults(&mut config);
        assert_eq!(
            names(&config),
            (None, default_ap_ssid(), default_usb_serial())
        );
        let stored = to_disk(&config);
        assert_eq!(names(&stored), (None, String::new(), String::new()));

        let mut reloaded = stored.clone();
        fill_defaults(&mut reloaded);
        assert_eq!(reloaded, config);
    }

    #[test]
    fn stored_defaults_are_dropped() {
        let mut config = DeviceConfig::default();
        fill_defaults(&mut config);
        config.network.as_mut().unwrap().hostname = Some(default_hostname());
        normalize_device_names(&mut config);
        assert_eq!(
            names(&to_disk(&config)),
            (None, String::new(), String::new())
        );
    }

    #[test]
    fn chosen_device_names_are_stored() {
        let mut config = DeviceConfig::default();
        fill_defaults(&mut config);
        config.network.as_mut().unwrap().hostname = Some("rack-3".to_string());
        config.wlan.as_mut().unwrap().ap.as_mut().unwrap().ssid = "Rack 3".to_string();
        config.usb.as_mut().unwrap().serial_number = "1234".to_string();
        normalize_device_names(&mut config);
        let chosen = (
            Some("rack-3".to_string()),
            "Rack 3".to_string(),
            "1234".to_string(),
        );
        assert_eq!(names(&config), chosen);
        assert_eq!(names(&to_disk(&config)), chosen);
    }
}
