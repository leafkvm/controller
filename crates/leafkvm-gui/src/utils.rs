// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use qrcode::render::svg;
use qrcode::QrCode;
use slint::Image;

/// `param` goes to reboot(2) and tells the bootloader what to do next:
/// "loader" for the USB download mode, "recovery" for its boot menu.
pub fn reboot(param: Option<&str>) {
    let mut cmd = std::process::Command::new("/sbin/reboot");
    cmd.args(param);
    cmd.status().unwrap();
    slint::quit_event_loop().unwrap();
}

pub fn factory_reset() {
    std::process::Command::new("/bin/systemctl")
        .arg("isolate")
        .arg("factory-reset.target")
        .status()
        .unwrap();
    slint::quit_event_loop().unwrap();
}

pub fn clear_config() {
    std::thread::spawn(|| {
        let dir = std::env::var_os("LEAFKVM_CONFIG_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/userdata/leafkvm"));
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        for name in ["config.json", "tokens.jsonl"] {
            let path = dir.join(name);
            let backup = dir.join(format!("{name}.bak.{ts}"));
            if let Err(e) = std::fs::rename(&path, &backup) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("failed to back up {}: {e}", path.display());
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        let _ = std::fs::remove_file(dir.join("config.tmp"));
        let _ = std::process::Command::new("/bin/systemctl")
            .args(["reset-failed", "leafkvm-server.service"])
            .status();
        let _ = std::process::Command::new("/bin/systemctl")
            .args(["start", "--no-block", "leafkvm-server.service"])
            .status();
    });
}

/// Wi-Fi network QR payload (`WIFI:` scheme). Scanners split fields on
/// `;` and find them by searching for `S:`/`P:`, so the special characters
/// in the SSID and passphrase are backslash-escaped.
pub fn wifi_qr_payload(ssid: &str, psk: Option<&str>) -> String {
    fn escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if matches!(c, '\\' | ';' | ',' | '"' | ':') {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }
    match psk {
        Some(psk) => format!("WIFI:T:WPA;S:{};P:{};H:false;;", escape(ssid), escape(psk)),
        None => format!("WIFI:T:nopass;S:{};H:false;;", escape(ssid)),
    }
}

pub fn generate_qr_svg(
    text: &str,
    max_size: u32,
    module_color: &str,
    background_color: &str,
) -> Result<Image, color_eyre::eyre::Error> {
    let code = QrCode::new(text)?;

    let svg = code
        .render()
        .max_dimensions(max_size, max_size)
        .dark_color(svg::Color(module_color))
        .light_color(svg::Color(background_color))
        .build();

    Ok(Image::load_from_svg_data(svg.as_bytes())?)
}
