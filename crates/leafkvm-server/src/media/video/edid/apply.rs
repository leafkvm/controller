// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Which capture input is active, and the EDID it presents to the source
//! machine.
//!
//! The EDID is what the *source* reads to decide which resolutions it may
//! output, so the configured payload is how the user steers the incoming
//! signal. The receiver holds it in RAM only, so it has to be pushed at
//! every boot as well as on every change — hence a supervised task rather
//! than a call at the end of the setter.
//!
//! The bridge daemon gets the EDID over D-Bus ([`bridge::apply_edid`]),
//! which also keeps it for every later bridge instance (the daemon forgets
//! it on a restart).
//!
//! The input itself follows `edid_config.mode`: pinned to HDMI or VGA, or
//! (AUTO) whatever the VGA converter's detect switch says — an
//! `adc-switch` evdev device the kernel reports from the converter's
//! sense line, watched by [`run_vga_detect`]. The resolution is published
//! as the read-only `active_video_input` property.
//!
//! Each input names one `edid/*.{hex,json}` entry in the file store; the server
//! converts that file into bytes only immediately before reaching the
//! receiver.

use std::sync::LazyLock;
use std::time::Duration;

use color_eyre::eyre;
use leafkvm_common::proto::{self, property::Prop};
use leafkvm_evdev::codes::SW_VIDEOOUT_INSERT;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::config;
use crate::media::video::bridge;
use crate::properties::{Bus, PropertySource};
use crate::utils::evdev_switch;

/// LED node driving the 5V aux rail on the HDMI connector. A VGA
/// converter is powered from it; an HDMI source must not see it driven.
const AUX_PWR: &str = "/sys/class/leds/hdmi-aux-pwr/brightness";

/// How long HPD is held low between clearing and setting the EDID —
/// enough for the source to register the disconnect and re-read on
/// reconnect.
const HPD_PULSE: Duration = Duration::from_millis(500);

/// The VGA converter's detect switch; None until the device has been read
/// (boards without the circuit have none, and stay None).
static VGA_DETECTED: LazyLock<watch::Sender<Option<bool>>> =
    LazyLock::new(|| watch::channel(None).0);

/// What [`run`] last resolved; None before its first pass.
static ACTIVE: LazyLock<watch::Sender<Option<proto::ActiveVideoInput>>> =
    LazyLock::new(|| watch::channel(None).0);

pub async fn run_vga_detect(shutdown: CancellationToken) -> eyre::Result<()> {
    evdev_switch::run("vga-detection", SW_VIDEOOUT_INSERT, shutdown, |on| {
        VGA_DETECTED.send_replace(Some(on));
    })
    .await
}

/// `active_video_input` for the property registry (read-only, runtime).
pub struct ActiveInputSource;

impl PropertySource for ActiveInputSource {
    fn number(&self) -> u32 {
        Prop::ActiveVideoInput(Default::default()).number()
    }
    fn current(&self) -> Option<Prop> {
        ACTIVE.borrow().clone().map(Prop::ActiveVideoInput)
    }
}

/// Supervised task managing the active input and its EDID.
pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut cfg_rx = config::subscribe();
    let mut det_rx = VGA_DETECTED.subscribe();
    let mut current: Option<Active> = None;
    let mut edid_error = String::new();
    loop {
        let cfg = cfg_rx.borrow_and_update().edid.clone().unwrap_or_default();
        let detected = *det_rx.borrow_and_update();
        let want = resolve(&cfg, detected);

        if current.as_ref() != Some(&want) {
            edid_error = apply(&want).await.unwrap_or_default();
            current = Some(want.clone());
        }

        let input = if want.vga {
            proto::VideoInput::Vga
        } else {
            proto::VideoInput::Hdmi
        };
        let active = proto::ActiveVideoInput {
            input: input as i32,
            vga_detected: detected.unwrap_or(false),
            edid_error: edid_error.clone(),
        };
        let changed = ACTIVE.send_if_modified(|cur| {
            if cur.as_ref() == Some(&active) {
                return false;
            }
            *cur = Some(active.clone());
            true
        });
        if changed {
            bus.property(Prop::ActiveVideoInput(active));
        }

        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            changed = cfg_rx.changed() => {
                if changed.is_err() {
                    return Ok(()); // config store is static; unreachable
                }
            }
            _ = det_rx.changed() => {}
        }
    }
}

/// What the receiver should be presenting: the capture input and the
/// file-store path of its entry. Editing the *idle* path changes nothing
/// the source can see and re-applying would pulse HPD for nothing, so
/// this — not the whole edid_config — is what decides a re-apply.
#[derive(Clone, PartialEq)]
struct Active {
    vga: bool,
    path: String,
}

fn resolve(cfg: &proto::EdidConfig, detected: Option<bool>) -> Active {
    let vga = match cfg.mode() {
        proto::VideoInputMode::Auto => detected.unwrap_or(false),
        proto::VideoInputMode::Hdmi => false,
        proto::VideoInputMode::Vga => true,
    };
    let path = if vga { &cfg.vga } else { &cfg.hdmi };
    Active {
        vga,
        path: path.clone(),
    }
}

/// A selected entry that cannot be applied presents no EDID, like the
/// no-EDID selection: the receiver must not keep showing the previous one
/// while the selection says otherwise. A failed apply leaves the receiver on
/// whatever it had — degraded, but not worth the daemon: the next config
/// change tries again. Returns why the selection is not presented, if so.
async fn apply(want: &Active) -> Option<String> {
    let (payload, mut error) = match super::resolve(&want.path, want.vga) {
        Ok(payload) => (payload, None),
        Err(reason) => {
            warn!(
                "configured EDID {:?} is unusable, presenting none: {reason}",
                want.path
            );
            (Vec::new(), Some(reason))
        }
    };
    if let Err(e) = try_apply(&want.path, want.vga, &payload).await {
        warn!("failed to apply EDID: {e:#}");
        error.get_or_insert(format!("{e:#}"));
    }
    error
}

async fn try_apply(path: &str, vga: bool, payload: &[u8]) -> eyre::Result<()> {
    let level = if vga { "255" } else { "0" };
    if let Err(e) = std::fs::write(AUX_PWR, level) {
        warn!("failed to set the HDMI aux 5V rail to {level}: {e}");
    }

    if payload.is_empty() {
        bridge::apply_edid(payload, HPD_PULSE).await?;
        info!("EDID cleared (no EDID presented)");
        return Ok(());
    }

    let info = super::parse_edid(payload).map_err(|e| eyre::eyre!(e))?;

    bridge::apply_edid(payload, HPD_PULSE).await?;

    info!(
        "EDID applied: {:?} ({}x{}), vga={vga}",
        std::path::Path::new(path)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy(),
        info.preferred_width,
        info.preferred_height
    );
    Ok(())
}
