// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

slint::include_modules!();

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    path::PathBuf,
    rc::Rc,
    sync::{atomic::AtomicBool, LazyLock, Mutex, OnceLock},
};

use color_eyre::eyre;
use leafkvm_common::proto::{self, property::Prop, request::Req, response::Resp, MacroPhase};
use leafkvm_common::utils::format_bytes;
use log::{debug, error, info, warn};
use serde::Deserialize;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};

use crate::{api, runtime_status, utils, virtual_media, BACKEND_PROXY};

// ---- Server state ----------------------------------------------------------
//
// The GUI is a reducer over the server's property_update stream (api.rs):
// on connect the server pushes every property, then every change. Most
// values land straight in slint globals; this cache keeps the ones we need
// outside a render — whole messages we edit-and-write-back (set_property
// replaces the whole message) and values that combine with each other
// (info list). The media page keeps its own (virtual_media).

#[derive(Default)]
struct ServerCache {
    network_config: proto::NetworkConfig,
    effective_sharing_mode: proto::NetworkSharingMode,
    wlan_config: proto::WlanConfig,
    language: proto::Language,
    edid_config: proto::EdidConfig,
    device_info: proto::DeviceInfo,
    static_info: proto::SystemStaticInfo,
    storage_space: proto::FileStoreSpace,
    current_ssid: String,
    wlan_scan: proto::WlanScanState,
    usb_config: proto::UsbConfig,
    /// Ethernet DHCP lease expiry, boot-time clock (0: none/unknown).
    lease_expiry_usec: u64,
    jiggler: proto::Jiggler,
    timezone: Option<String>,
    /// None until the server has sent it.
    auth_settings: Option<proto::AuthSettings>,
}

static CACHE: LazyLock<Mutex<ServerCache>> = LazyLock::new(Default::default);

#[derive(Default)]
struct TailscaleCmdTracker {
    pid: Option<u32>,
    pending: bool,
    action: String,
    output: String,
    login_url: Option<String>,
    cancelled: bool,
    early_events: HashMap<u32, Vec<proto::tailscale_command_event::Event>>,
}

static TAILSCALE_CMD: LazyLock<Mutex<TailscaleCmdTracker>> = LazyLock::new(Default::default);

static WINDOW: OnceLock<Weak<AppWindow>> = OnceLock::new();

/// Whether the HDMI preview is currently meant to be visible on the local
/// touchscreen. The `set_video_socket` registration is in-memory state on
/// the server side, so it's lost whenever the server restarts; we mirror
/// the desired state here so we can re-push it on every (re)connect.
static VIDEO_PREVIEW_SHOWN: AtomicBool = AtomicBool::new(false);

pub struct UiHandler;

impl api::Handler for UiHandler {
    fn connected(&self) {
        // The server just (re)started from our point of view: re-push the
        // connection-scoped preview registration and ask for the on-demand
        // properties the burst excludes.
        register_video_socket();
        request_on_demand();
        refresh_macros();
    }

    fn disconnected(&self) {
        reset_server_state();
        runtime_status::backend_disconnected();
    }

    fn initial_state_received(&self) {
        runtime_status::backend_ready();
    }

    fn property_update(&self, prop: Prop) {
        handle_property(prop);
    }

    fn event(&self, event: proto::event::Event) {
        handle_event(event);
    }
}

/// The server connection dropped: everything on screen was reduced from
/// it and is now stale. Drop the caches, reset every server-fed slint
/// global to its default, dismiss the server-driven popups and park the
/// UI until the reconnect replay repopulates it and marks the backend ready.
fn reset_server_state() {
    *CACHE.lock().unwrap() = ServerCache::default();
    *TAILSCALE_CMD.lock().unwrap() = TailscaleCmdTracker::default();
    virtual_media::reset();

    // The HDMI preview overlay is composited by the backend, not slint,
    // and ScreenView only turns it off via its own back button — which
    // the forced page change skips. Turn it off ourselves, and forget
    // the shown state so the reconnect replay doesn't re-register it.
    VIDEO_PREVIEW_SHOWN.store(false, std::sync::atomic::Ordering::Relaxed);
    let backend_proxy = BACKEND_PROXY.get().unwrap();
    backend_proxy.set_show_video(Default::default());
    // Wake the screen so the disconnect is actually visible.
    backend_proxy.reset_screen_timeout();

    slint::invoke_from_event_loop(|| {
        let Some(ui) = WINDOW.get().and_then(|w| w.upgrade()) else {
            return;
        };

        // Server-driven dialogs: whatever they were asking about (pending
        // RustDesk login, manual-auth grant) died with the connection.
        ui.invoke_hide_rustdesk_popup();
        ui.invoke_hide_manual_auth_popup();
        ui.invoke_hide_sharing_reconnect_popup();
        let approval = ui.global::<AuthStatus>();
        approval.set_open_access(false);
        approval.set_approval(true);
        approval.set_read_only_password(false);
        approval.set_control_password(false);
        approval.set_full_password(false);
        approval.set_no_method_enabled(false);

        ui.global::<VideoStatus>().set_video(Default::default());
        ui.global::<UsbStatus>().set_usb(Default::default());
        ui.global::<SystemStatus>().set_system(Default::default());
        ui.global::<EthernetStatus>()
            .set_ethernet(Default::default());
        ui.global::<NetworkSharingStatus>()
            .set_sharing(Default::default());
        ui.global::<WlanStatus>().set_wlan(Default::default());
        ui.global::<RemoteAccessStatus>()
            .set_remote(Default::default());
        ui.global::<ManualAuthStatus>()
            .set_pending(Default::default());
        ui.global::<WlanForm>().set_draft(Default::default());
        ui.global::<UsbMediaForm>().set_draft(Default::default());
        ui.global::<EthernetForm>().set_draft(Default::default());
        ui.global::<VideoPreview>().set_config(Default::default());
        ui.global::<MacroStatus>().set_state(Default::default());
        ui.global::<MacroPicker>().set_choices(Default::default());

        let global = ui.global::<GlobalState>();
        global.set_page(ActivePage::MainPage);
        global.set_wlanpage(WlanPage::SelectWlan);
        global.set_usbpage(UsbPage::Functions);
        global.set_network_sharing_page(NetworkSharingModePage::EthToWifiRouter);
        global.set_main_page_current_tab(0);
    })
    .unwrap();
}

/// Called by the status reducer on the Slint event loop, never the poll task.
pub(crate) fn apply_runtime_status(status: RuntimeStatus) {
    let Some(ui) = WINDOW.get().and_then(|window| window.upgrade()) else { return };
    if ui.get_runtime_status() == status {
        return;
    }
    log::info!("GUI status: {status:?}");
    ui.set_runtime_status(status);
    let backend = BACKEND_PROXY.get().unwrap();
    backend.reset_screen_timeout();
    if status == RuntimeStatus::Ready {
        ui.global::<GlobalState>().set_page(ActivePage::MainPage);
    } else {
        // The DRM video overlay and popup windows are outside page routing.
        // Dismiss them too when a system status takes over the display.
        VIDEO_PREVIEW_SHOWN.store(false, std::sync::atomic::Ordering::Relaxed);
        backend.set_show_video(Default::default());
        ui.global::<VideoPreview>().set_config(Default::default());
        register_video_socket();
        ui.invoke_hide_rustdesk_popup();
        ui.invoke_hide_manual_auth_popup();
        ui.invoke_hide_sharing_reconnect_popup();
    }
}

/// Daemon-owned properties excluded from the burst; polled while the
/// tab that shows them could be visible (i.e. always, cheaply).
fn request_on_demand() {
    api::request_property(Prop::TailscaleStatus(Default::default()));
    api::request_property(Prop::RustdeskStatus(Default::default()));
    virtual_media::refresh();
}

// ---- Tailscale status JSON (localapi passthrough) --------------------------

#[derive(Debug, Deserialize)]
pub struct RpcTailscaleUser {
    #[serde(rename = "ID")]
    pub id: u64,
    #[serde(rename = "LoginName")]
    pub login_name: String,
}

#[derive(Debug, Deserialize)]
pub struct RpcTailscaleSelf {
    #[serde(rename = "UserID")]
    pub user_id: Option<u64>,
    #[serde(rename = "HostName")]
    pub host_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RpcTailscaleStatus {
    #[serde(rename = "Version")]
    pub version: String,
    #[serde(rename = "BackendState")]
    pub backend_state: String,
    #[serde(rename = "TailscaleIPs", default)]
    pub tailscale_ips: Option<Vec<String>>,
    #[serde(rename = "Self", default)]
    pub self_info: Option<RpcTailscaleSelf>,
    #[serde(rename = "User", default)]
    pub user: Option<HashMap<String, RpcTailscaleUser>>,
}

#[derive(Debug, Deserialize)]
pub struct RpcTailscalePrefs {
    #[serde(rename = "RouteAll", default)]
    pub route_all: bool,
    #[serde(rename = "CorpDNS", default)]
    pub corp_dns: bool,
    #[serde(rename = "ControlURL", default)]
    pub control_url: String,
}

// ---- Tailscale login server -------------------------------------------------

/// Tailscale's own coordination server, the CLI's default.
const TAILSCALE_LOGIN_SERVER: &str = "https://controlplane.tailscale.com";

/// A login server as typed: trimmed, `https://` when no scheme is given,
/// no trailing slash. Errors are "empty" or "invalid", which the page words.
fn normalize_login_server(input: &str) -> Result<String, &'static str> {
    let input = input.trim();
    if input.is_empty() {
        return Err("empty");
    }
    let url = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or("invalid")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || host.starts_with(':') || url.contains(char::is_whitespace) {
        return Err("invalid");
    }
    Ok(url.trim_end_matches('/').to_string())
}

/// Whether two login servers are the same; "" is the official one, and
/// login.tailscale.com is another name for it.
fn same_login_server(a: &str, b: &str) -> bool {
    let canonical = |url: &str| {
        let url = url.trim_end_matches('/').to_ascii_lowercase();
        match url.as_str() {
            "" | "https://login.tailscale.com" => TAILSCALE_LOGIN_SERVER.to_string(),
            _ => url,
        }
    };
    canonical(a) == canonical(b)
}

/// The prefs' login server when it is not the official one, else "".
fn custom_login_server(control_url: &str) -> &str {
    if same_login_server(control_url, "") {
        ""
    } else {
        control_url
    }
}

/// The login server's host, for display.
fn login_server_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// The command that logs in to `target` ("" for the official server).
/// Logging in to the official server while it is the one in use stays a
/// plain `tailscale up`, which keeps every setting. Anything else takes
/// `tailscale login`: `tailscale up` refuses while any setting differs from
/// its default (a custom server included) unless all of them are repeated,
/// whereas `login` starts from a fresh profile. That resets Accept Routes
/// and Accept DNS, so they are carried over by hand.
fn tailscale_login_args(target: &str, current: &str, prefs: Option<(bool, bool)>) -> Vec<String> {
    if same_login_server(target, "") && same_login_server(current, "") {
        return vec!["up".into()];
    }
    let target = if target.is_empty() {
        TAILSCALE_LOGIN_SERVER
    } else {
        target
    };
    let mut args = vec!["login".into(), format!("--login-server={target}")];
    if let Some((accept_routes, accept_dns)) = prefs {
        args.push(format!("--accept-routes={accept_routes}"));
        args.push(format!("--accept-dns={accept_dns}"));
    }
    args
}

// ---- slint state update helpers --------------------------------------------

fn update_video_status(update_fn: impl FnOnce(&mut VideoState) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<VideoStatus>();
        let mut cur_state = global.get_video();
        update_fn(&mut cur_state);
        global.set_video(cur_state);
        // The preview follows the signal: see `push_video_preview`.
        push_video_preview(&ui);
    })
    .unwrap();
}

/// Hand the preview settings to the DRM backend, with the preview off while
/// there is no signal. The backend keeps the last converted frame under the
/// window: left on, that frame would stay visible through the translucent
/// title bar after the signal is lost, and come back for a moment when it
/// returns. Turning it off clears that buffer.
fn push_video_preview(ui: &AppWindow) {
    let Some(backend_proxy) = BACKEND_PROXY.get() else {
        return;
    };
    let config = ui.global::<VideoPreview>().get_config();
    let signal = ui.global::<VideoStatus>().get_video().hdmi_connected;
    backend_proxy.set_show_video(leafkvm_common::VideoPreviewConfig {
        scale_factor: config.scale as u8,
        offset: (config.offset_x as i16, config.offset_y as i16),
        show: config.show && signal,
    });
}

pub(crate) fn update_usb_status(update_fn: impl FnOnce(&mut UsbState) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<UsbStatus>();
        let mut cur_state = global.get_usb();
        update_fn(&mut cur_state);
        global.set_usb(cur_state);
    })
    .unwrap();
}

fn update_system_status(update_fn: impl FnOnce(&mut SystemState) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<SystemStatus>();
        let mut cur_state = global.get_system();
        update_fn(&mut cur_state);
        global.set_system(cur_state);
    })
    .unwrap();
}

fn update_ethernet_status(update_fn: impl FnOnce(&mut EthernetState) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<EthernetStatus>();
        let mut cur_state = global.get_ethernet();
        update_fn(&mut cur_state);
        global.set_ethernet(cur_state);
    })
    .unwrap();
}

fn update_network_sharing_status(
    update_fn: impl FnOnce(&mut NetworkSharingState) + Send + 'static,
) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<NetworkSharingStatus>();
        let mut cur_state = global.get_sharing();
        update_fn(&mut cur_state);
        global.set_sharing(cur_state);
    })
    .unwrap();
}

fn update_wlan_status(update_fn: impl FnOnce(&mut WlanState) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<WlanStatus>();
        let mut cur_state = global.get_wlan();
        update_fn(&mut cur_state);
        global.set_wlan(cur_state);
    })
    .unwrap();
}

fn update_remote_access_status(update_fn: impl FnOnce(&mut RemoteAccessState) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<RemoteAccessStatus>();
        let mut cur_state = global.get_remote();
        update_fn(&mut cur_state);
        global.set_remote(cur_state);
    })
    .unwrap();
}

fn update_wlan_form(update_fn: impl FnOnce(&mut WlanDraft) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<WlanForm>();
        let mut cur_state = global.get_draft();
        update_fn(&mut cur_state);
        global.set_draft(cur_state);
    })
    .unwrap();
}

fn update_ethernet_form(update_fn: impl FnOnce(&mut EthernetDraft) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };

        let global = ui.global::<EthernetForm>();
        let mut cur_state = global.get_draft();
        update_fn(&mut cur_state);
        global.set_draft(cur_state);
    })
    .unwrap();
}

// ---- Property reducer ------------------------------------------------------

fn handle_property(prop: Prop) {
    match prop {
        Prop::VideoInputState(v) => {
            // Wake up the screen when video input status changes.
            BACKEND_PROXY.get().unwrap().reset_screen_timeout();
            update_video_status(move |cur_state| set_hdmi_status(cur_state, &v));
        }
        Prop::EdidConfig(e) => {
            let mode = match e.mode() {
                proto::VideoInputMode::Auto => "AUTO",
                proto::VideoInputMode::Hdmi => "HDMI",
                proto::VideoInputMode::Vga => "VGA",
            };
            CACHE.lock().unwrap().edid_config = e;
            update_video_status(move |cur_state| cur_state.input_mode = mode.into());
        }
        Prop::ActiveVideoInput(a) => {
            let vga = a.input() == proto::VideoInput::Vga;
            update_video_status(move |cur_state| cur_state.vga_mode = vga);
        }
        Prop::NetworkConfig(c) => {
            CACHE.lock().unwrap().network_config = c.clone();
            apply_network_config(c);
        }
        Prop::EffectiveSharingMode(m) => {
            CACHE.lock().unwrap().effective_sharing_mode = m.mode();
            rebuild_sharing_status();
        }
        Prop::EthernetState(s) => apply_ethernet_state(s),
        Prop::PoeStatus(p) => {
            update_system_status(move |cur_state| cur_state.poe_powered = p.powered);
        }
        Prop::WlanConfig(c) => {
            CACHE.lock().unwrap().wlan_config = c.clone();
            apply_wlan_config(c);
            update_tailscale_default_cdn();
        }
        Prop::WlanState(s) => {
            update_wlan_status(move |cur_state| {
                cur_state.status.wlan_operational_state = SharedString::from(&s.operational_state);
                cur_state.status.wlan_ip =
                    SharedString::from(s.ipv4.as_deref().unwrap_or("No IPv4"));
            });
        }
        Prop::WpaState(w) => apply_wpa_state(w),
        Prop::WlanScanState(s) => apply_scan_state(s),
        Prop::DeviceInfo(d) => {
            CACHE.lock().unwrap().device_info = d.clone();
            update_system_status(move |cur_state| {
                cur_state.version = SharedString::from(&d.software_version);
            });
            rebuild_info_list();
        }
        Prop::Language(l) => {
            CACHE.lock().unwrap().language = l.clone();
            resolve_langauge_settings(&l);
            update_tailscale_default_cdn();
        }
        Prop::TimezoneConfig(t) => {
            CACHE.lock().unwrap().timezone = t.timezone;
            update_tailscale_default_cdn();
        }
        Prop::DisplaySettings(d) => apply_display_settings(d),
        Prop::AuthSettings(a) => apply_auth_settings(a),
        Prop::AuthPasswordsState(p) => apply_auth_passwords(p),
        Prop::AuthLoginState(s) => {
            slint::invoke_from_event_loop(move || {
                if let Some(ui) = WINDOW.get().and_then(|w| w.upgrade()) {
                    ui.global::<AuthStatus>()
                        .set_no_method_enabled(s.no_method_enabled);
                }
            })
            .unwrap();
        }
        Prop::SystemStaticInfo(i) => {
            CACHE.lock().unwrap().static_info = i;
            rebuild_info_list();
        }
        Prop::SystemMetrics(m) => {
            update_system_status(move |cur_state| {
                cur_state.metrics.cpu_temp = m.cpu_temperature_celsius as i32;
                cur_state.metrics.cpu_usage = m.cpu_usage_percent;
                cur_state.metrics.cpu_freq = m.cpu_frequency_mhz;
                cur_state.metrics.pwr_voltage = m.supply_voltage_mv as f32 / 1000.0;
                cur_state.metrics.ddr_bandwidth = m
                    .ddr
                    .as_ref()
                    .map(|d| {
                        format!(
                            "{:.2} / {:.2} GB/s ({:.0}%)",
                            (d.read_bytes_per_second as f64 + d.write_bytes_per_second as f64)
                                / 1e9,
                            d.peak_bytes_per_second as f64 / 1e9,
                            d.bandwidth_usage_percent
                        )
                    })
                    .unwrap_or_default()
                    .into();
                cur_state.metrics.ram_usage =
                    m.mem_used_bytes as f32 / m.mem_total_bytes.max(1) as f32;
                cur_state.metrics.cpu_usage_text = format!("{:.0} %", m.cpu_usage_percent).into();
                cur_state.metrics.cpu_load = format!(
                    "{:.2} / {:.2} / {:.2}",
                    m.cpu_load_avg, m.cpu_load_avg_5m, m.cpu_load_avg_15m
                )
                .into();
                cur_state.metrics.cpu_temp_text =
                    format!("{:.1} °C", m.cpu_temperature_celsius).into();
                cur_state.metrics.cpu_freq_text = format!("{:.0} MHz", m.cpu_frequency_mhz).into();
                cur_state.metrics.ddr_clock = m
                    .ddr
                    .as_ref()
                    .map(|d| {
                        format!(
                            "{:.0} MHz / {} bit",
                            d.frequency_hz as f64 / 1e6,
                            d.bus_width_bits
                        )
                    })
                    .unwrap_or_default()
                    .into();
                cur_state.metrics.memory_used = format!(
                    "{} / {}",
                    format_bytes(m.mem_total_bytes.saturating_sub(m.mem_available_bytes)),
                    format_bytes(m.mem_total_bytes)
                )
                .into();
                cur_state.metrics.supply_voltage =
                    format!("{:.2} V", m.supply_voltage_mv as f32 / 1000.0).into();
                cur_state.metrics.hdmi_5v = format!("{:.2} V", m.hdmi_5v_mv as f32 / 1000.0).into();
                cur_state.metrics.usb1_current = format!("{} mA", m.usb1_current_ma).into();
                cur_state.metrics.usb2_current = format!("{} mA", m.usb2_current_ma).into();
            });
        }
        Prop::SystemTime(t) => {
            update_system_status(move |cur_state| {
                cur_state.time.datetime = SharedString::from(&t.local_time);
                cur_state.time.uptime_days = (t.uptime_secs / 86_400) as i32;
                cur_state.time.uptime_clock = format_uptime_clock(t.uptime_secs).into();
            });
        }
        Prop::UsbConfig(c) => {
            CACHE.lock().unwrap().usb_config = c.clone();
            update_usb_status(move |cur_state| {
                cur_state.mode_status = UsbModeStatus {
                    absolute_mouse: c.absolute_mouse,
                    relative_mouse: c.relative_mouse,
                    keyboard: c.keyboard,
                    mass_storage: c.mass_storage,
                };
            });
        }
        Prop::Jiggler(j) => {
            let enabled = j.enabled;
            CACHE.lock().unwrap().jiggler = j;
            update_usb_status(move |cur_state| {
                cur_state.jiggler_enabled = enabled;
            });
        }
        Prop::UsbState(s) => {
            update_usb_status(move |cur_state| {
                cur_state.is_connected = s.state == "configured";
                cur_state.state = s.state.into();
            });
        }
        Prop::FileStoreSpace(s) => {
            CACHE.lock().unwrap().storage_space = s;
            virtual_media::space_changed(s);
            rebuild_info_list();
        }
        Prop::VirtualMediaState(v) => virtual_media::medium_changed(v),
        Prop::TailscaleStatus(t) => apply_tailscale_status(t),
        Prop::TailscaleEnabled(e) => {
            update_remote_access_status(move |cur_state| {
                cur_state.tailscale_disabled = !e.enabled;
            });
        }
        Prop::VpnInstallState(v) => apply_vpn_install_state(v),
        Prop::RustdeskStatus(r) => {
            update_remote_access_status(move |cur_state| {
                cur_state.rustdesk_self_id = format_rd_id(r.self_id).into();
                cur_state.rustdesk_status = r.latency_ms;
            });
        }
        // Nothing on this screen shows the rest (TLS, SSH keys, encoder,
        // OTA, macros, ...).
        _ => {}
    }
}

fn set_hdmi_status(cur_state: &mut VideoState, video_state: &proto::VideoInputState) {
    use proto::{VideoInputError as Error, VideoInputStage as Stage};

    cur_state.audio_rate = match video_state.audio_sample_rate_hz {
        0 => SharedString::new(),
        rate => format!("{} kHz", f64::from(rate) / 1000.0).into(),
    };
    let streaming = video_state.ready;
    cur_state.hdmi_connected = streaming;
    if streaming {
        cur_state.hdmi_error = false;
        cur_state.input_status = SharedString::new();
        let fps = video_state.frames_per_second.round();
        cur_state.hdmi_status_string = SharedString::from(format!(
            "{}x{}@{}",
            video_state.width, video_state.height, fps
        ));
        let mode = format!(
            "{}x{} @ {:.2} Hz",
            video_state.width, video_state.height, video_state.frames_per_second
        );
        cur_state.hdmi_details = match video_state.color.as_ref().map(input_color_text) {
            Some(color) if !color.is_empty() => format!("{mode}\n{color}"),
            _ => mode,
        }
        .into();
        cur_state.hdmi_timing = video_state
            .timings
            .as_ref()
            .map(input_timing_text)
            .unwrap_or_default()
            .into();
        cur_state.hdmi_width = video_state.width as i32;
        cur_state.hdmi_height = video_state.height as i32;
        return;
    }
    // Coarse on purpose: the bridge log has the details. A single failed
    // attempt still counts as detecting, as sources often need a retry.
    let status = match video_state.error() {
        Error::NoSignal => match video_state.stage() {
            Stage::NoEdid => "no-edid",
            Stage::Connecting | Stage::WaitClock => "no-signal",
            _ => "no-source",
        },
        Error::NoLock if video_state.failure_count >= 2 => "unstable",
        Error::NoLock | Error::None => "detecting",
        Error::OutOfRange => "unsupported",
    };
    cur_state.hdmi_error = matches!(status, "unstable" | "unsupported");
    cur_state.input_status = status.into();
}

/// The input timing, in HDMI's own terms so not translated.
fn input_timing_text(t: &proto::VideoSourceTimings) -> String {
    let axis = |active, total, front, sync, positive, back| {
        let polarity = if positive { '+' } else { '-' };
        format!(
            "active {active}, total {total}\nfront {front}, sync {sync} ({polarity}), back {back}"
        )
    };
    let horizontal = axis(
        t.horizontal_active,
        t.horizontal_total,
        t.horizontal_front_porch,
        t.horizontal_sync_width,
        t.horizontal_sync_positive,
        t.horizontal_back_porch,
    );
    let vertical = axis(
        t.vertical_active,
        t.vertical_total,
        t.vertical_front_porch,
        t.vertical_sync_width,
        t.vertical_sync_positive,
        t.vertical_back_porch,
    );
    format!(
        "{:.2} MHz\nH {horizontal}\nV {vertical}",
        t.pixel_clock_hz as f64 / 1e6
    )
}

/// What the source signals, in HDMI's own terms so not translated; anything
/// it leaves unspecified is left out. Shorter than the web page's, to fit.
fn input_color_text(color: &proto::VideoSourceColor) -> String {
    use proto::{
        VideoSourceColorSpace as Space, VideoSourceEncoding as Encoding, VideoSourceRange as Range,
    };

    let encoding = match color.encoding() {
        Encoding::Unspecified => None,
        Encoding::Rgb => Some("RGB"),
        Encoding::Yuv444 => Some("YUV 4:4:4"),
        Encoding::Yuv422 => Some("YUV 4:2:2"),
        Encoding::Yuv420 => Some("YUV 4:2:0"),
    };
    let depth =
        (color.bits_per_component != 0).then(|| format!("{}-bit", color.bits_per_component));
    let space = match color.space() {
        Space::Unspecified => None,
        Space::Bt601525 => Some("BT.601 (525)"),
        Space::Bt601625 => Some("BT.601 (625)"),
        Space::Bt709 => Some("BT.709"),
        Space::Bt2020Ncl => Some("BT.2020"),
    };
    let range = match color.range() {
        Range::Unspecified => None,
        Range::Limited => Some("limited"),
        Range::Full => Some("full"),
    };
    let mut parts: Vec<&str> = Vec::new();
    parts.extend(encoding);
    parts.extend(depth.as_deref());
    parts.extend(space);
    parts.extend(range);
    parts.join(", ")
}

fn sharing_mode_to_ui(mode: proto::NetworkSharingMode) -> &'static str {
    match mode {
        proto::NetworkSharingMode::None => "None",
        proto::NetworkSharingMode::EthToWifiRouter => "EthToWifiRouter",
        proto::NetworkSharingMode::EthToWifiBridge => "EthToWifiBridge",
        proto::NetworkSharingMode::WifiToEth => "WifiToEth",
    }
}

fn sharing_mode_to_page(mode: proto::NetworkSharingMode) -> NetworkSharingModePage {
    match mode {
        proto::NetworkSharingMode::None | proto::NetworkSharingMode::EthToWifiRouter => {
            NetworkSharingModePage::EthToWifiRouter
        }
        proto::NetworkSharingMode::EthToWifiBridge => NetworkSharingModePage::EthToWifiBridge,
        proto::NetworkSharingMode::WifiToEth => NetworkSharingModePage::WifiToEth,
    }
}

fn sharing_page_to_mode(page: NetworkSharingModePage) -> proto::NetworkSharingMode {
    match page {
        NetworkSharingModePage::EthToWifiRouter => proto::NetworkSharingMode::EthToWifiRouter,
        NetworkSharingModePage::EthToWifiBridge => proto::NetworkSharingMode::EthToWifiBridge,
        NetworkSharingModePage::WifiToEth => proto::NetworkSharingMode::WifiToEth,
    }
}

/// Ethernet address settings and configured sharing mode.
fn apply_network_config(config: proto::NetworkConfig) {
    let addr_mode: SharedString = match config.ipv4_mode() {
        proto::Ipv4Mode::Dhcp => "DHCP",
        proto::Ipv4Mode::Static => "Static",
        proto::Ipv4Mode::Disabled => "None",
    }
    .into();

    let static_settings = match &config.ipv4_static {
        None => EthernetStaticSettings {
            ip: "192.168.88.100/24".into(),
            gateway: "".into(),
            dns: "".into(),
            dhcp_server: false,
        },
        Some(s) => {
            let prefix = leafkvm_common::utils::ipv4_mask_to_prefix(
                s.netmask.parse().unwrap_or(Ipv4Addr::new(255, 255, 255, 0)),
            )
            .unwrap_or(24);

            EthernetStaticSettings {
                ip: format!("{}/{}", s.address, prefix).into(),
                gateway: s.gateway.clone().unwrap_or_default().into(),
                dns: s.dns.join(",").into(),
                dhcp_server: s.dhcp_server.is_some(),
            }
        }
    };
    let addr_mode_for_form = addr_mode.clone();
    let static_settings_for_form = static_settings.clone();

    update_ethernet_status(move |cur_state| {
        cur_state.addr_mode = addr_mode;
        cur_state.static_settings = static_settings;
    });
    update_ethernet_form(move |cur_state| {
        cur_state.addr_mode = addr_mode_for_form;
        cur_state.static_settings = static_settings_for_form;
    });

    rebuild_sharing_status();
}

/// Sharing status: the configured mode rides on `network_config`, the
/// effective one on its own property, so either arriving rebuilds from
/// whatever the cache holds for the other half.
fn rebuild_sharing_status() {
    let (configured, effective) = {
        let cache = CACHE.lock().unwrap();
        (
            cache.network_config.sharing_mode(),
            cache.effective_sharing_mode,
        )
    };
    update_network_sharing_status(move |cur_state| {
        cur_state.mode = sharing_mode_to_ui(configured).into();
        cur_state.configured_mode = sharing_mode_to_ui(configured).into();
        cur_state.effective_mode = sharing_mode_to_ui(effective).into();
        cur_state.matches = configured == effective;
    });
}

fn apply_ethernet_state(network_state: proto::NetworkState) {
    debug!("Ethernet network state: {:?}", network_state);

    update_ethernet_status(move |cur_state| {
        cur_state.status.state = SharedString::from(&network_state.operational_state);
        cur_state.status.ip =
            SharedString::from(network_state.ipv4.as_deref().unwrap_or("No IPv4"));

        let lease = network_state.dhcp_lease.as_ref();
        let expiry = lease.map_or(0, |l| l.lease_expiry_usec);
        CACHE.lock().unwrap().lease_expiry_usec = expiry;
        if let Some(lease) = lease {
            cur_state.status.gateway = first_and_count(&lease.routers).into();
            cur_state.status.dns = first_and_count(&lease.dns_servers).into();
            cur_state.status.dhcp_server = SharedString::from(&lease.server_id);
            cur_state.status.prefix_len = netmask_prefix(&lease.netmask);
            cur_state.status.lease_active = !lease.ip.is_empty();
            cur_state.status.lease_secs =
                (expiry.saturating_sub(lease.lease_timestamp_usec) / 1_000_000) as i32;
        } else {
            cur_state.status.gateway = SharedString::from("");
            cur_state.status.dns = SharedString::from("");
            cur_state.status.dhcp_server = SharedString::from("");
            cur_state.status.prefix_len = 0;
            cur_state.status.lease_active = false;
            cur_state.status.lease_secs = 0;
        };
        cur_state.status.lease_remaining_secs = lease_remaining_secs(expiry);
    });
}

/// One row's worth of a list: the first entry, and how many more
/// ("192.168.1.1 +2"); a line each would overflow the row.
fn first_and_count(list: &[String]) -> String {
    match list {
        [] => String::new(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} +{}", rest.len()),
    }
}

/// Prefix length of a dotted netmask ("255.255.255.0" -> 24); 0 when it
/// doesn't parse.
fn netmask_prefix(netmask: &str) -> i32 {
    netmask
        .parse::<std::net::Ipv4Addr>()
        .map_or(0, |m| u32::from(m).count_ones() as i32)
}

/// Seconds until the lease expiry (boot-time clock, as networkd reports
/// it: /proc/uptime is the same clock); 0 when unknown or past.
fn lease_remaining_secs(expiry_usec: u64) -> i32 {
    if expiry_usec == 0 {
        return 0;
    }
    let uptime = std::fs::read_to_string("/proc/uptime").ok().and_then(|s| {
        let secs = s.split_whitespace().next()?;
        secs.parse::<f64>().ok()
    });
    match uptime {
        Some(up) => (expiry_usec as f64 / 1e6 - up).max(0.0) as i32,
        None => 0,
    }
}

fn wlan_band_to_ui(band: proto::WlanBand) -> &'static str {
    match band {
        proto::WlanBand::WlanBand24Ghz => "2.4GHz",
        proto::WlanBand::WlanBand5Ghz => "5GHz",
    }
}

/// Wireless mode and AP settings: both status and edit form.
fn apply_wlan_config(config: proto::WlanConfig) {
    let mode = config.mode();
    let mode_text: SharedString = match mode {
        proto::WlanMode::Ap => "AP",
        proto::WlanMode::Station => "Station",
        proto::WlanMode::Disabled => "None",
    }
    .into();
    let mode_text_for_form = mode_text.clone();

    let ap = config.ap.unwrap_or_default();
    let ap_setting = wlanApSetting {
        ap_band: wlan_band_to_ui(ap.band()).into(),
        ap_ssid: ap.ssid.into(),
        ap_psk: ap.psk.unwrap_or_default().into(),
    };
    let ap_setting_for_form = ap_setting.clone();

    update_wlan_status(move |cur_state| {
        cur_state.mode = mode_text;
        cur_state.ap_setting = ap_setting;
        if mode != proto::WlanMode::Station {
            cur_state.station_scan_ready = false;
        }
    });
    update_wlan_form(move |cur_state| {
        cur_state.mode = mode_text_for_form;
        cur_state.ap_setting = ap_setting_for_form;
    });
}

fn apply_wpa_state(wpa: proto::WpaState) {
    debug!("WPA state: {:?}", wpa);
    let ssid = wpa.ssid.clone().unwrap_or_default();
    let ssid_changed = {
        let mut cache = CACHE.lock().unwrap();
        let changed = cache.current_ssid != ssid;
        cache.current_ssid = ssid;
        changed
    };

    update_wlan_status(move |cur_state| {
        let frequency = wpa.frequency_mhz.unwrap_or(0);
        cur_state.status.wlan_wpa_state = SharedString::from(&wpa.wpa_state);
        cur_state.current.wlan_ssid = SharedString::from(wpa.ssid.as_deref().unwrap_or_default());
        cur_state.current.wlan_signal_strength = wpa.signal_strength_dbm.unwrap_or(-127);
        cur_state.current.wlan_saved = true;
        cur_state.current.wlan_a_band = frequency > 5000;
        cur_state.current.wlan_g_band = frequency > 0 && frequency < 5000;
    });
    if ssid_changed {
        refresh_wlan_lists();
    }
}

/// The wlan_scan_state property is the single truth on scanning: the list
/// shows (station_scan_ready) whenever no scan is running, and carries the
/// results of the last completed scan.
fn apply_scan_state(scan: proto::WlanScanState) {
    let scanning = scan.scanning;
    CACHE.lock().unwrap().wlan_scan = scan;
    update_wlan_status(move |cur_state| cur_state.station_scan_ready = !scanning);
    refresh_wlan_lists();
}

/// Sort the last scan into the page's lists. The connected network has
/// its own row, so this also runs when that network changes.
fn refresh_wlan_lists() {
    let (scan, curr_wlan_ssid) = {
        let cache = CACHE.lock().unwrap();
        (cache.wlan_scan.clone(), cache.current_ssid.clone())
    };
    let auth_text = |wlan: &proto::WlanSsid| -> SharedString {
        match wlan.auth() {
            proto::WlanAuth::Open => "Open".into(),
            proto::WlanAuth::Eap => "EAP".into(),
            proto::WlanAuth::Psk => "PSK".into(),
        }
    };
    let map_wlan = |wlan: &proto::WlanSsid| wlanInformation {
        wlan_ssid: SharedString::from(&wlan.ssid),
        wlan_signal_strength: wlan.signal_level,
        wlan_saved: wlan.saved,
        wlan_auth: auth_text(wlan),
        wlan_a_band: wlan.a_band,
        wlan_g_band: wlan.g_band,
    };
    let others = || scan.ssids.iter().filter(|x| x.ssid != curr_wlan_ssid);
    let wlans_avail: Vec<wlanInformation> = others().filter(|x| !x.saved).map(map_wlan).collect();
    let wlans_saved: Vec<wlanInformation> = others().filter(|x| x.saved).map(map_wlan).collect();
    let current_auth = scan
        .ssids
        .iter()
        .find(|x| x.ssid == curr_wlan_ssid)
        .map(auth_text);

    update_wlan_status(move |cur_state| {
        cur_state.available = ModelRc::from(Rc::new(VecModel::from(wlans_avail)).clone());
        cur_state.saved = ModelRc::from(Rc::new(VecModel::from(wlans_saved)).clone());
        if let Some(auth) = current_auth {
            cur_state.current.wlan_auth = auth;
        }
    });
}

fn update_tailscale_default_cdn() {
    let default_cdn = {
        let cache = CACHE.lock().unwrap();
        let country = cache
            .wlan_config
            .country
            .as_deref()
            .or(cache.wlan_config.autodetected_country.as_deref());
        let lang = cache
            .language
            .preferred_language
            .as_deref()
            .or(cache.language.last_webpage_language.as_deref());
        let simplified_zh = matches!(lang, Some("zh-CN" | "zh-Hans"));
        let china_tz = matches!(
            cache.timezone.as_deref(),
            Some(
                "Asia/Shanghai"
                    | "Asia/Urumqi"
                    | "Asia/Chongqing"
                    | "Asia/Chungking"
                    | "Asia/Harbin"
                    | "Asia/Kashgar"
                    | "PRC"
            )
        );
        country == Some("CN") || (china_tz && simplified_zh)
    };
    update_remote_access_status(move |cur_state| {
        cur_state.tailscale_default_cdn = default_cdn;
    });
}

fn format_mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

fn apply_vpn_install_state(state: proto::VpnInstallState) {
    let phase = match state.phase() {
        proto::VpnInstallPhase::Idle => "idle",
        proto::VpnInstallPhase::Downloading => "downloading",
        proto::VpnInstallPhase::Extracting => "extracting",
        proto::VpnInstallPhase::Installing => "installing",
        proto::VpnInstallPhase::Completed => "completed",
        proto::VpnInstallPhase::Failed => "failed",
    };
    let (progress, detail) = match state.download {
        Some(ref dl) if phase == "downloading" => {
            if let Some(total) = dl.total.filter(|&t| t > 0) {
                let frac = (dl.received as f64 / total as f64).clamp(0.0, 1.0) as f32;
                let pct = (frac * 100.0).round() as u32;
                let detail = format!(
                    "{} / {} MB ({pct}%)",
                    format_mb(dl.received),
                    format_mb(total)
                );
                (frac, detail)
            } else {
                (-1.0, format!("{} MB", format_mb(dl.received)))
            }
        }
        _ => (-1.0, String::new()),
    };
    let version = state.version.unwrap_or_default();
    let error = state.error.unwrap_or_default();
    let completed = phase == "completed";

    update_remote_access_status(move |cur_state| {
        cur_state.tailscale_install = TailscaleInstallState {
            phase: phase.into(),
            version: version.into(),
            progress,
            detail: detail.into(),
            error: error.into(),
        };
    });

    if completed {
        api::request_property(Prop::TailscaleStatus(Default::default()));
    }
}

fn extract_first_url(text: &str) -> Option<String> {
    for prefix in ["https://", "http://"] {
        if let Some(start) = text.find(prefix) {
            let rest = &text[start..];
            let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
            let url = rest[..end].trim_end_matches(|c: char| matches!(c, '.' | ',' | ')' | ']'));
            if url.len() > prefix.len() {
                return Some(url.to_string());
            }
        }
    }
    None
}

fn tailscale_error_summary(output: &str, exit_code: Option<i32>) -> String {
    let trimmed = output.trim();
    if !trimmed.is_empty() {
        let last_lines: Vec<&str> = trimmed
            .lines()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .take(3)
            .collect();
        let joined = last_lines.into_iter().rev().collect::<Vec<_>>().join(" ");
        if joined.chars().count() > 140 {
            let truncated: String = joined.chars().take(137).collect();
            return format!("{truncated}...");
        }
        return joined;
    }
    match exit_code {
        Some(code) => format!("Exit code {code}"),
        None => "Terminated".to_string(),
    }
}

fn start_tailscale_command(action: &'static str, args: Vec<String>, silent: bool) {
    {
        let mut tracker = TAILSCALE_CMD.lock().unwrap();
        if let Some(prev_pid) = tracker.pid.take() {
            api::terminate_tailscale_command(prev_pid);
        }
        *tracker = TailscaleCmdTracker {
            pid: None,
            pending: true,
            action: action.to_string(),
            output: String::new(),
            login_url: None,
            cancelled: false,
            early_events: HashMap::new(),
        };
    }

    if !silent {
        update_remote_access_status(move |cur_state| {
            cur_state.tailscale_command = TailscaleCommandState {
                active: true,
                running: true,
                action: action.into(),
                login_url: "".into(),
                login_qrcode: Default::default(),
                error: "".into(),
            };
        });
    }

    tokio::spawn(async move {
        match api::run_tailscale_command(args).await {
            Ok(pid) => {
                let replay = {
                    let mut tracker = TAILSCALE_CMD.lock().unwrap();
                    tracker.pending = false;
                    if tracker.cancelled {
                        api::terminate_tailscale_command(pid);
                        tracker.early_events.clear();
                        Vec::new()
                    } else {
                        tracker.pid = Some(pid);
                        let events = tracker.early_events.remove(&pid).unwrap_or_default();
                        tracker.early_events.clear();
                        events
                    }
                };
                for ev in replay {
                    handle_tailscale_command_event(proto::TailscaleCommandEvent {
                        pid,
                        event: Some(ev),
                    });
                }
            }
            Err(e) => {
                {
                    let mut tracker = TAILSCALE_CMD.lock().unwrap();
                    tracker.pending = false;
                    tracker.early_events.clear();
                }
                error!("tailscale {action} failed to start: {e}");
                let err_msg = e.to_string();
                update_remote_access_status(move |cur_state| {
                    cur_state.tailscale_command = TailscaleCommandState {
                        active: true,
                        running: false,
                        action: action.into(),
                        login_url: "".into(),
                        login_qrcode: Default::default(),
                        error: err_msg.into(),
                    };
                });
            }
        }
    });
}

fn cancel_tailscale_command() {
    let pid = {
        let mut tracker = TAILSCALE_CMD.lock().unwrap();
        tracker.cancelled = true;
        tracker.pid.take()
    };
    if let Some(pid) = pid {
        api::terminate_tailscale_command(pid);
    }
    update_remote_access_status(|cur_state| {
        cur_state.tailscale_command = TailscaleCommandState::default();
    });
}

fn dismiss_tailscale_command() {
    *TAILSCALE_CMD.lock().unwrap() = TailscaleCmdTracker::default();
    update_remote_access_status(|cur_state| {
        cur_state.tailscale_command = TailscaleCommandState::default();
    });
}

fn handle_tailscale_command_event(event: proto::TailscaleCommandEvent) {
    use proto::tailscale_command_event::Event as E;

    let Some(ev) = event.event else {
        return;
    };

    {
        let mut tracker = TAILSCALE_CMD.lock().unwrap();
        if tracker.pid.is_none() && tracker.pending {
            tracker.early_events.entry(event.pid).or_default().push(ev);
            return;
        }
    }

    match ev {
        E::Output(chunk) => {
            let new_url = {
                let mut tracker = TAILSCALE_CMD.lock().unwrap();
                if tracker.pid != Some(event.pid) {
                    return;
                }
                tracker.output.push_str(&chunk);
                let found = extract_first_url(&tracker.output);
                if found.is_some() && found != tracker.login_url {
                    tracker.login_url = found.clone();
                    found
                } else {
                    None
                }
            };
            if let Some(url) = new_url {
                info!("Tailscale login URL detected: {url}");
                let _ = slint::invoke_from_event_loop(move || {
                    let qr =
                        match crate::utils::generate_qr_svg(&url, 140, "#ffffff", "transparent") {
                            Ok(img) => img,
                            Err(e) => {
                                error!("Failed to generate Tailscale login QR: {e}");
                                return;
                            }
                        };
                    if let Some(ui) = WINDOW.get().and_then(|w| w.upgrade()) {
                        let global = ui.global::<RemoteAccessStatus>();
                        let mut cur = global.get_remote();
                        cur.tailscale_command.active = true;
                        cur.tailscale_command.login_url = url.into();
                        cur.tailscale_command.login_qrcode = qr;
                        global.set_remote(cur);
                    }
                });
            }
        }
        E::Exit(exit) => {
            let (action, output, cancelled) = {
                let mut tracker = TAILSCALE_CMD.lock().unwrap();
                if tracker.pid != Some(event.pid) {
                    return;
                }
                tracker.pid = None;
                (
                    tracker.action.clone(),
                    tracker.output.clone(),
                    tracker.cancelled,
                )
            };
            api::request_property(Prop::TailscaleStatus(Default::default()));

            if cancelled || exit.exit_code == Some(0) {
                update_remote_access_status(|cur_state| {
                    cur_state.tailscale_command = TailscaleCommandState::default();
                });
            } else {
                let err_msg = tailscale_error_summary(&output, exit.exit_code);
                update_remote_access_status(move |cur_state| {
                    cur_state.tailscale_command = TailscaleCommandState {
                        active: true,
                        running: false,
                        action: action.into(),
                        login_url: "".into(),
                        login_qrcode: Default::default(),
                        error: err_msg.into(),
                    };
                });
            }
        }
    }
}

fn apply_tailscale_status(status: proto::TailscaleStatus) {
    update_remote_access_status(move |cur_state| {
        let installed = status.installed;
        let empty = |state: &str| TailscaleStatus {
            ip: "".into(),
            ips: "".into(),
            other_ips: "".into(),
            status: state.into(),
            status_good: false,
            username: "".into(),
            version: "".into(),
            hostname: "".into(),
            installed,
            has_prefs: false,
            accept_routes: false,
            accept_dns: false,
            login_server: "".into(),
            login_server_host: "".into(),
        };
        if !status.daemon_active {
            cur_state.tailscale = empty("TailscaleDaemonNotActive");
            return;
        }
        let parsed: RpcTailscaleStatus = match serde_json::from_str(&status.status_json) {
            Ok(s) => s,
            Err(e) => {
                warn!("Failed to parse tailscale status: {}", e);
                cur_state.tailscale = empty("Unknown");
                return;
            }
        };
        let prefs: Option<RpcTailscalePrefs> = if status.prefs_json.is_empty() {
            None
        } else {
            serde_json::from_str(&status.prefs_json).ok()
        };

        let login_server = prefs
            .as_ref()
            .map_or("", |p| custom_login_server(&p.control_url));
        let tailscale_ips = parsed.tailscale_ips.unwrap_or_default();
        let ip = tailscale_ips
            .iter()
            .find(|addr| addr.contains('.'))
            .or_else(|| tailscale_ips.first())
            .cloned()
            .unwrap_or(String::from("No IP"));
        let ips_joined = tailscale_ips.join("\n");
        let other_ips = tailscale_ips
            .iter()
            .filter(|addr| **addr != ip)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");

        let username = parsed
            .self_info
            .as_ref()
            .and_then(|self_info| self_info.user_id)
            .and_then(|user_id| {
                parsed.user.as_ref().and_then(|users| {
                    users
                        .values()
                        .find(|user| user.id == user_id)
                        .map(|u| u.login_name.clone())
                })
            })
            .unwrap_or_default();

        cur_state.tailscale = TailscaleStatus {
            ip: ip.into(),
            ips: ips_joined.into(),
            other_ips: other_ips.into(),
            status: parsed.backend_state.clone().into(),
            status_good: parsed.backend_state == "Running",
            username: username.into(),
            version: parsed.version.into(),
            hostname: parsed
                .self_info
                .as_ref()
                .map(|s| s.host_name.as_deref().unwrap_or("").into())
                .unwrap_or_default(),
            installed,
            has_prefs: prefs.is_some(),
            accept_routes: prefs.as_ref().is_some_and(|p| p.route_all),
            accept_dns: prefs.as_ref().is_some_and(|p| p.corp_dns),
            login_server: login_server.into(),
            login_server_host: login_server_host(login_server).into(),
        };
    });
}

fn apply_display_settings(settings: proto::DisplaySettings) {
    let settings = leafkvm_common::display::DisplaySettings {
        max_brightness: settings.max_brightness,
        dim_after: settings.dim_after_secs,
        off_after: settings.off_after_secs,
        wake_on_activity: settings.wake_on_activity,
        rotate: match settings.rotate() {
            proto::Rotation::R0 => leafkvm_common::Rotation::R0,
            proto::Rotation::R90 => leafkvm_common::Rotation::R90,
            proto::Rotation::R180 => leafkvm_common::Rotation::R180,
            proto::Rotation::R270 => leafkvm_common::Rotation::R270,
        },
    };
    BACKEND_PROXY.get().unwrap().set_display_settings(settings);
}

fn format_uptime_clock(uptime_secs: u64) -> String {
    let hours = (uptime_secs % 86_400) / 3_600;
    let minutes = (uptime_secs % 3_600) / 60;
    format!("{:02}:{:02}", hours, minutes)
}

/// Rebuilds the system info page from the cached static-info, storage and
/// device-identity properties — whichever arrived last.
fn rebuild_info_list() {
    let (static_info, storage, device) = {
        let cache = CACHE.lock().unwrap();
        (
            cache.static_info.clone(),
            cache.storage_space,
            cache.device_info.clone(),
        )
    };

    // Raw values: the page words and translates them.
    let sys_info = SysInfo {
        os: static_info.os_name.into(),
        kernel: static_info.kernel_version.into(),
        hostname: static_info.hostname.into(),
        cpu_model: static_info.cpu_model_name.into(),
        cpu_cores: static_info.cpu_cores_logical as i32,
        memory_total: format_bytes(static_info.mem_total_bytes).into(),
        storage_used: format_bytes(storage.bytes_used).into(),
        storage_free: format_bytes(storage.bytes_free).into(),
        software_version: device.software_version.clone().into(),
        // No product code: the board revision is all a person at the device
        // can act on. Empty means the OTP descriptor is missing or fails its
        // checksum.
        hardware_version: device
            .hardware_version
            .as_ref()
            .map(|hw| format!("v{}.{}", hw.major, hw.minor))
            .unwrap_or_default()
            .into(),
        eth_mac: static_info.eth_mac.into(),
        wlan_mac: static_info.wlan_mac.into(),
    };

    update_system_status(move |cur_state| {
        cur_state.info = sys_info;
        cur_state.device_id = device.device_id.clone().into();
        if !device.device_id.is_empty() {
            // A 16-char device ID typically has 33 modules including the quiet
            // zone: this limit selects 3px per module (99px total).
            if let Ok(device_id_qr) =
                utils::generate_qr_svg(&device.device_id, 125, "#ffffff", "transparent")
            {
                cur_state.device_id_qrcode = device_id_qr.clone();
            }
        }
    });
}

// ---- Macro playback --------------------------------------------------------

fn update_macro_status(update_fn: impl FnOnce(&mut MacroState) + Send + 'static) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().and_then(Weak::upgrade) else { return };
        let global = ui.global::<MacroStatus>();
        let mut state = global.get_state();
        update_fn(&mut state);
        global.set_state(state);
    })
    .unwrap();
}

fn apply_macro_event(state: &mut MacroState, event: proto::MacroEvent) {
    if let (Some(current), Some(total)) = (event.cur_step, event.all_step) {
        if total > 0 && current <= total {
            state.progress = format!("{current}/{total}").into();
        }
    }
    if let Some(message) = event.message {
        state.message = message.into();
        return;
    }
    match event.phase() {
        MacroPhase::Started => {
            state.current = event.name.into();
            state.message = SharedString::default();
            state.progress = SharedString::default();
            state.running = true;
            state.paused = false;
            state.failed = false;
            state.failed_msg = SharedString::default();
        }
        MacroPhase::Paused => state.paused = true,
        MacroPhase::Resumed => state.paused = false,
        MacroPhase::Finished | MacroPhase::Cancelled | MacroPhase::Failed => {
            state.running = false;
            state.paused = false;
            state.failed = event.phase() == MacroPhase::Failed;
            state.failed_msg = event.error.into();
        }
        _ => {}
    }
}

fn handle_macro_event(event: proto::MacroEvent) {
    update_macro_status(move |state| apply_macro_event(state, event));
}

// The existing 200px ChoicePopup uses unelided 18px text. Use conservative
// glyph widths for its 138px text slot; the value keeps the full store path.
fn macro_choice_label(name: &str) -> String {
    let width = |ch: char| match ch {
        ' ' => 6,
        'M' | 'W' | 'm' | 'w' | '@' => 18,
        ch if !ch.is_ascii() => 18,
        ch if ch.is_ascii_uppercase() => 14,
        ch if ch.is_ascii_alphanumeric() => 12,
        _ => 18,
    };
    if name.chars().map(width).sum::<usize>() <= 138 {
        return name.to_owned();
    }
    let mut label = String::new();
    let mut used = 0;
    for ch in name.chars() {
        if used + width(ch) > 120 {
            break;
        }
        label.push(ch);
        used += width(ch);
    }
    label.push('…');
    label
}

fn saved_macro_files(files: proto::ListFilesResponse) -> Vec<(String, String)> {
    let mut entries: Vec<_> = files
        .entries
        .into_iter()
        .filter(|entry| entry.kind == proto::FileKind::Regular as i32)
        .filter_map(|entry| {
            // Match the server's case-sensitive stored-source contract.
            let stem = entry.name.strip_suffix(".rhai")?;
            Some((stem.to_owned(), format!("macros/{}", entry.name)))
        })
        .collect();
    entries.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then(a.0.cmp(&b.0))
    });
    entries
}

fn refresh_macros() {
    if !api::is_connected() {
        return;
    }
    update_macro_status(|state| state.loading = true);
    tokio::spawn(async {
        let result = async {
            match api::request(Req::ListFiles(proto::ListFilesRequest {
                path: "macros".into(),
            }))
            .await?
            {
                Some(Resp::ListFiles(files)) => Ok(saved_macro_files(files)),
                _ => Err(eyre::eyre!("Unexpected macro list response")),
            }
        }
        .await;
        slint::invoke_from_event_loop(move || {
            let Some(ui) = WINDOW.get().and_then(Weak::upgrade) else { return };
            let global = ui.global::<MacroStatus>();
            let mut state = global.get_state();
            state.loading = false;
            match result {
                Ok(files) => {
                    let choices: Vec<_> = files
                        .into_iter()
                        .map(|(name, path)| Choice {
                            text: macro_choice_label(&name).into(),
                            value: path.into(),
                        })
                        .collect();
                    ui.global::<MacroPicker>()
                        .set_choices(ModelRc::from(Rc::new(VecModel::from(choices))));
                    state.failed = false;
                    state.failed_msg = SharedString::default();
                }
                Err(error) => {
                    state.failed = true;
                    state.failed_msg = error.to_string().into();
                }
            }
            global.set_state(state);
        })
        .unwrap();
    });
}

fn run_macro(path: String) {
    let Some(ui) = WINDOW.get().and_then(Weak::upgrade) else { return };
    let global = ui.global::<MacroStatus>();
    let mut state = global.get_state();
    if state.running || state.loading || !api::is_connected() {
        return;
    }
    let name = std::path::Path::new(&path)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("Macro")
        .to_owned();
    state.current = name.clone().into();
    state.message = SharedString::default();
    state.progress = SharedString::default();
    state.running = true;
    state.paused = false;
    state.failed = false;
    state.failed_msg = SharedString::default();
    global.set_state(state);
    tokio::spawn(async move {
        let result: eyre::Result<()> = async {
            match api::request(Req::RunMacro(proto::RunMacroRequest {
                source: Some(proto::run_macro_request::Source::Path(path)),
                ..Default::default()
            }))
            .await?
            {
                Some(Resp::RunMacro(response)) if response.error.is_empty() => Ok(()),
                Some(Resp::RunMacro(response)) => Err(eyre::eyre!("{}", response.error)),
                _ => Err(eyre::eyre!("Unexpected macro playback response")),
            }
        }
        .await;
        if let Err(error) = result {
            // Match the WLAN connection error handler: only fail the current attempt.
            update_macro_status(move |state| {
                if state.running && state.current.as_str() == name {
                    state.running = false;
                    state.failed = true;
                    state.failed_msg = error.to_string().into();
                }
            });
        }
        // Success is reflected by playback events, which may already be finished.
    });
}

// ---- Events ----------------------------------------------------------------

fn handle_event(event: proto::event::Event) {
    use proto::event::Event as E;
    match event {
        E::WpaEvent(e) => handle_wpa_event(e),
        E::RustdeskCmEvent(e) => handle_rustdesk_cm_event(e),
        E::ManualAuthRequested(r) => show_manual_auth(r),
        E::ManualAuthCancelled(c) => hide_manual_auth(c.request_id),
        E::FilesChanged(_) => {
            virtual_media::files_changed();
            refresh_macros();
        }
        E::MacroEvent(event) => handle_macro_event(event),
        // The server picked a scratch path and polls it; render the next
        // frame into it (the backend renames it into place when complete).
        E::GuiScreenshotRequested(r) => {
            info!("gui screenshot requested: {}", r.path);
            BACKEND_PROXY
                .get()
                .unwrap()
                .request_screenshot(std::path::PathBuf::from(r.path));
        }
        E::TailscaleCommandEvent(e) => handle_tailscale_command_event(e),
        // Everything else is addressed to remote clients rather than the
        // local UI (e.g. target screenshots).
        _ => {}
    }
}

fn handle_wpa_event(event: proto::WpaEvent) {
    use proto::wpa_event::Event as E;
    match event.event {
        // Scan progress; the wlan_scan_state property is the truth here.
        Some(E::ScanStarted(_)) | Some(E::ScanResults(_)) | None => {}
        Some(E::SsidDisabled(d)) => {
            warn!(
                "failed to connect to selected wlan: {}, reason is {}",
                d.ssid, d.reason
            );
            fail_wlan_connect(d.ssid, d.reason);
        }
        Some(E::StateChange(s)) => {
            info!("wpa state changed: {} - {}", s.ssid, s.state);
            if s.state == "COMPLETED" {
                // Association done; the IP and signal info trail behind it
                // as wlan_state / wpa_state pushes.
                update_wlan_form(move |cur_state| {
                    if cur_state.is_connecting && cur_state.to_connect.wlan_ssid.as_str() == s.ssid
                    {
                        cur_state.is_connecting = false;
                        cur_state.failed = false;
                        cur_state.username = Default::default();
                        cur_state.psk = Default::default();
                    }
                });
            }
        }
    }
}

/// Show the failure, if the progress screen is up for this network.
fn fail_wlan_connect(ssid: String, message: String) {
    update_wlan_form(move |cur_state| {
        if cur_state.is_connecting && cur_state.to_connect.wlan_ssid.as_str() == ssid {
            cur_state.failed = true;
            cur_state.failed_msg = SharedString::from(message);
        }
    });
}

fn handle_rustdesk_cm_event(event: proto::RustdeskCmEvent) {
    use proto::rustdesk_cm_event::Event as E;
    match event.event {
        Some(E::LoginRequest(login)) => {
            // Wake up the screen for new RustDesk connection requests.
            BACKEND_PROXY.get().unwrap().reset_screen_timeout();
            update_remote_access_status(move |info| {
                info.rustdesk_connection_id = login.conn_id;
                info.rustdesk_peer_id = login.peer_id.into();
                info.rustdesk_peer_name = login.name.into();
            });
            slint::invoke_from_event_loop(move || {
                if let Some(window) = WINDOW.get().and_then(|w| w.upgrade()) {
                    window.invoke_show_rustdesk_popup();
                }
            })
            .unwrap();
        }
        Some(E::ConnectionClosed(closed)) => {
            slint::invoke_from_event_loop(move || {
                if let Some(window) = WINDOW.get().and_then(|w| w.upgrade()) {
                    let g = window.global::<RemoteAccessStatus>();
                    if g.get_remote().rustdesk_connection_id == closed.conn_id {
                        window.invoke_hide_rustdesk_popup();
                    }
                }
            })
            .unwrap();
        }
        None => {}
    }
}

/// A web client asked for a token via POST /api/auth/manual; the server
/// forwards it only to this session. Show the confirmation dialog — the
/// person at the screen picks the tier to grant.
fn show_manual_auth(request: proto::ManualAuthRequested) {
    BACKEND_PROXY.get().unwrap().reset_screen_timeout();
    slint::invoke_from_event_loop(move || {
        let Some(window) = WINDOW.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let global = window.global::<ManualAuthStatus>();
        global.set_pending(ManualAuthState {
            request_id: request.request_id as i32,
            client_ip: request.client_ip.into(),
            name: SharedString::from(request.name),
        });
        // What the client asked for, else full; the person picks.
        let tier = match request.requested_tier.as_str() {
            "" => "full",
            asked => asked,
        };
        global.set_selected_tier(tier.into());
        window.invoke_show_manual_auth_popup();
    })
    .unwrap();
}

// ---- Access approval ------------------------------------------------------

/// The auth_settings property: the Authentication page.
fn apply_auth_settings(approval: proto::AuthSettings) {
    CACHE.lock().unwrap().auth_settings = Some(approval);
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let status = ui.global::<AuthStatus>();
        status.set_open_access(approval.open_access);
        status.set_approval(!approval.approval_off);
    })
    .unwrap();
}

/// Which tiers have a password (the Passwords page).
fn apply_auth_passwords(state: proto::AuthPasswordsState) {
    slint::invoke_from_event_loop(move || {
        let Some(ui) = WINDOW.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let has = |tier: &str| state.tiers_with_password.iter().any(|t| t == tier);
        let status = ui.global::<AuthStatus>();
        status.set_read_only_password(has("read_only"));
        status.set_control_password(has("control"));
        status.set_full_password(has("full"));
    })
    .unwrap();
}

/// Sets or removes a tier's password; its row says "Saving…" meanwhile.
fn save_auth_password(tier: SharedString, password: Option<SharedString>) {
    fn set_saving(ui: &AppWindow, tier: &str, saving: bool) {
        let status = ui.global::<AuthStatus>();
        match tier {
            "read_only" => status.set_read_only_saving(saving),
            "control" => status.set_control_saving(saving),
            _ => status.set_full_saving(saving),
        }
    }
    let Some(ui) = WINDOW.get().and_then(|w| w.upgrade()) else {
        return;
    };
    set_saving(&ui, &tier, true);
    tokio::spawn(async move {
        api::set_auth_password(tier.to_string(), password.map(Into::into)).await;
        slint::invoke_from_event_loop(move || {
            if let Some(ui) = WINDOW.get().and_then(|w| w.upgrade()) {
                set_saving(&ui, &tier, false);
            }
        })
        .unwrap();
    });
}

/// Writes auth_settings, changing what `edit` changes on the last value
/// the server sent (set_property replaces the whole message).
fn write_auth_settings(edit: impl FnOnce(&mut proto::AuthSettings)) {
    let Some(mut approval) = CACHE.lock().unwrap().auth_settings else {
        warn!("access approval: not known yet, not written");
        return;
    };
    edit(&mut approval);
    api::set_property(Prop::AuthSettings(approval));
}

/// The client stopped waiting (browser closed): withdraw its dialog.
fn hide_manual_auth(request_id: u32) {
    slint::invoke_from_event_loop(move || {
        if let Some(window) = WINDOW.get().and_then(|w| w.upgrade()) {
            if window.global::<ManualAuthStatus>().get_pending().request_id == request_id as i32 {
                window.invoke_hide_manual_auth_popup();
            }
        }
    })
    .unwrap();
}

// ---- Settings writers ------------------------------------------------------
//
// set_property replaces the whole message, so every writer starts from the
// cached last-known value and edits only what its form owns.

fn apply_wlan_ap_settings() {
    let Some(ui) = WINDOW.get().unwrap().upgrade() else {
        error!("Failed to upgrade WINDOW weak reference");
        return;
    };
    let cur_state = ui.global::<WlanForm>().get_draft();

    let mode = match cur_state.mode.as_str() {
        "Station" => proto::WlanMode::Station,
        "AP" => proto::WlanMode::Ap,
        "None" => proto::WlanMode::Disabled,
        _ => {
            error!("Invalid wlan ap mode: {}", cur_state.mode);
            return;
        }
    };

    let ssid = cur_state.ap_setting.ap_ssid.to_string();
    let psk = Some(cur_state.ap_setting.ap_psk.to_string()).filter(|s| !s.is_empty());
    let band = match cur_state.ap_setting.ap_band.as_str() {
        "2.4GHz" => proto::WlanBand::WlanBand24Ghz,
        "5GHz" => proto::WlanBand::WlanBand5Ghz,
        _ => {
            error!("Invalid Ap Band: {}", cur_state.ap_setting.ap_band);
            return;
        }
    };

    info!(
        "Applying wlan-ap settings: mode={:?}, ssid={:?}, band={:?}",
        mode, ssid, band
    );

    let mut config = CACHE.lock().unwrap().wlan_config.clone();
    config.set_mode(mode);
    if mode == proto::WlanMode::Ap {
        let ap = config.ap.get_or_insert_with(Default::default);
        ap.ssid = ssid;
        ap.psk = psk;
        ap.set_band(band);
    }
    tokio::spawn(async move {
        if let Err(e) = api::set_property_wait(Prop::WlanConfig(config)).await {
            error!("failed to apply wlan settings: {e}");
            // Rejected: nothing will be pushed, so put back what is in effect.
            let config = CACHE.lock().unwrap().wlan_config.clone();
            apply_wlan_config(config);
        }
    });
}

fn apply_ethernet_settings() {
    let Some(ui) = WINDOW.get().unwrap().upgrade() else {
        error!("Failed to upgrade WINDOW weak reference");
        return;
    };
    let cur_state = ui.global::<EthernetForm>().get_draft();

    let mode = match cur_state.addr_mode.as_str() {
        "DHCP" => proto::Ipv4Mode::Dhcp,
        "Static" => proto::Ipv4Mode::Static,
        "None" => proto::Ipv4Mode::Disabled,
        _ => {
            error!("Invalid ethernet address mode: {}", cur_state.addr_mode);
            return;
        }
    };

    let ip = leafkvm_common::utils::parse_ip_cidr(&cur_state.static_settings.ip);

    let gateway: Option<String> = if cur_state.static_settings.gateway.is_empty() {
        None
    } else {
        Some(cur_state.static_settings.gateway.to_string())
    };

    let dns: Vec<String> = cur_state
        .static_settings
        .dns
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let dhcp_server_enabled = cur_state.static_settings.dhcp_server;

    info!(
        "Applying ethernet settings: mode={:?}, ip={:?}, gateway={:?}, dns={:?}, dhcp_server={}",
        mode, ip, gateway, dns, dhcp_server_enabled
    );

    let mut config = CACHE.lock().unwrap().network_config.clone();
    config.set_ipv4_mode(mode);
    if mode == proto::Ipv4Mode::Static {
        if let Ok((ip, prefix)) = ip {
            config.ipv4_static = Some(proto::Ipv4StaticConfig {
                address: ip.to_string(),
                netmask: leafkvm_common::utils::ipv4_prefix_to_mask(prefix)
                    .unwrap_or(Ipv4Addr::new(255, 255, 255, 0))
                    .to_string(),
                gateway,
                dns,
                dhcp_server: dhcp_server_enabled.then_some(proto::DhcpServerConfig {
                    pool_offset: 10,
                    pool_size: 100,
                }),
            });
        }
    }
    api::set_property(Prop::NetworkConfig(config));
}

fn set_network_sharing_enabled(enabled: bool) {
    let Some(ui) = WINDOW.get().unwrap().upgrade() else {
        error!("Failed to upgrade WINDOW weak reference");
        return;
    };
    let global = ui.global::<GlobalState>();
    let selected_mode = sharing_page_to_mode(global.get_network_sharing_page());

    let mode = if enabled {
        selected_mode
    } else {
        proto::NetworkSharingMode::None
    };

    let mut config = CACHE.lock().unwrap().network_config.clone();
    config.set_sharing_mode(mode);

    tokio::spawn(async move {
        if let Err(e) = api::set_property_wait(Prop::NetworkConfig(config)).await {
            error!("Failed to set network sharing mode: {}", e);
            return;
        }
        // The resulting state (configured + effective mode, wlan/ethernet
        // fallout) arrives as property broadcasts.
        if enabled && mode == proto::NetworkSharingMode::EthToWifiRouter {
            slint::invoke_from_event_loop(|| {
                if let Some(window) = WINDOW.get().and_then(|w| w.upgrade()) {
                    window.invoke_show_sharing_reconnect_popup();
                }
            })
            .unwrap();
        }
    });
}

fn generate_ap_qrcode() {
    let ap = CACHE
        .lock()
        .unwrap()
        .wlan_config
        .ap
        .clone()
        .unwrap_or_default();

    let qr_content = utils::wifi_qr_payload(&ap.ssid, ap.psk.as_deref());

    update_wlan_status(move |cur_state| {
        // Fits the 240px screen with the popup's 93px of chrome. A typical
        // AP payload needs 33 modules + quiet zone: 3px each (123px).
        if let Ok(ap_qr_img) = utils::generate_qr_svg(&qr_content, 140, "#ffffff", "transparent") {
            cur_state.ap_qrcode = ap_qr_img.clone();
        }
    });
}

fn set_input_mode(mode: &str) {
    let parsed = match mode {
        "HDMI" => proto::VideoInputMode::Hdmi,
        "VGA" => proto::VideoInputMode::Vga,
        _ => proto::VideoInputMode::Auto,
    };
    let mut config = CACHE.lock().unwrap().edid_config.clone();
    // The popup reports only explicit user choices now (see ChoicePopup's
    // `accepted`), so the spurious startup/echo writes are gone. Re-confirming
    // the current mode is still a no-op: skip it so an unchanged selection
    // doesn't re-apply the EDID and pulse HPD for nothing.
    if config.mode() == parsed {
        return;
    }
    config.set_mode(parsed);
    api::set_property(Prop::EdidConfig(config));
}

// ---- Language --------------------------------------------------------------

fn resolve_langauge_settings(settings: &proto::Language) {
    // The user's explicit choice wins; otherwise follow the language last
    // used on the web frontend.
    let language = settings
        .preferred_language
        .clone()
        .or_else(|| settings.last_webpage_language.clone())
        .unwrap_or_else(|| "en".to_string());

    let language = language.replace("-", "_");
    debug!("New language selected: {}", language);

    slint::invoke_from_event_loop(move || {
        let res = slint::select_bundled_translation(language.as_str()).or_else(|err| {
            if let Some((base, _)) = language.split_once('_') {
                slint::select_bundled_translation(base)
            } else {
                Err(err)
            }
        });
        if res.is_err() {
            warn!(
                "Failed to load language translation for {}, fallback to en",
                language
            );
            let _ = slint::select_bundled_translation("en");
        } else {
            info!("Loaded language translation for {}", language);
        }
    })
    .unwrap();
}

// ---- Misc ------------------------------------------------------------------

fn format_rd_id(n: i64) -> String {
    let s = format!(
        "{:03} {:03} {:03}",
        n / 1_000_000 % 1000,
        n / 1000 % 1000,
        n % 1000
    );
    if n > 999_999_999 {
        format!("{} {s}", n / 1_000_000_000)
    } else {
        s
    }
}

/// (Re)register the HDMI preview video socket with the server to match the
/// current `VIDEO_PREVIEW_SHOWN` state. Called both when the user toggles
/// the preview and on every (re)connect — the latter is what makes the
/// preview auto-recover after a server restart.
fn register_video_socket() {
    let Some(backend_proxy) = BACKEND_PROXY.get() else {
        return;
    };
    let show = VIDEO_PREVIEW_SHOWN.load(std::sync::atomic::Ordering::Relaxed);
    let path = match backend_proxy.get_video_socket_path() {
        Some(p) => p.to_string_lossy().to_string(),
        None => {
            if show {
                warn!("Video socket path unavailable, cannot register preview");
            }
            return;
        }
    };
    api::set_video_socket(show.then_some(path));
}

pub fn run_app(control_socket: Option<PathBuf>) -> eyre::Result<()> {
    let ui = AppWindow::new()?;

    WINDOW.set(ui.as_weak()).map_err(|_| "").unwrap();

    runtime_status::start(ui.as_weak());

    api::start(
        control_socket.unwrap_or_else(|| api::DEFAULT_CONTROL_SOCKET.into()),
        UiHandler,
    );

    let weak = ui.as_weak();
    ui.global::<VirtualKeyboardHandler>().on_key_pressed({
        move |key| {
            weak.unwrap()
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: key.clone() });
            weak.unwrap()
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: key });
        }
    });

    // Macro callbacks use the same persistent session as the other controls.
    let macros = ui.global::<MacroStatus>();
    macros.on_refresh(refresh_macros);
    macros.on_run(|path| run_macro(path.to_string()));
    macros.on_pause(|| api::act("pause_macro", Req::PauseMacro(Default::default())));
    macros.on_resume(|| api::act("resume_macro", Req::ResumeMacro(Default::default())));
    macros.on_stop(|| api::act("cancel_macro", Req::CancelMacro(Default::default())));

    let g = ui.global::<GlobalState>();
    let weak = ui.as_weak();

    ui.global::<VideoPreview>()
        .on_video_preview_config_changed(move || {
            let window = weak.upgrade().unwrap();
            push_video_preview(&window);

            // Only (re)register the video socket when the show state actually
            // flips — scale/offset changes also fire this callback and don't
            // need a re-register. The desired state is mirrored into
            // VIDEO_PREVIEW_SHOWN so the reconnect path can replay it. The
            // registration follows the page, not the signal.
            let show = window.global::<VideoPreview>().get_config().show;
            if VIDEO_PREVIEW_SHOWN.swap(show, std::sync::atomic::Ordering::Relaxed) != show {
                register_video_socket();
            }
        });

    ui.global::<WlanStatus>().on_scan(move || {
        info!("Wlan scan fired by gui!");
        api::scan_wlan();
    });

    ui.global::<WlanForm>()
        .on_connect(move |ssid, has_password, username, psk| {
            info!("Wlan connect fired by gui! ssid={:?}", ssid);
            let ssid = ssid.to_string();
            let username = Some(username.to_string()).filter(|u| !u.is_empty());
            let psk: Option<String> = has_password.then(|| psk.into());
            tokio::spawn(async move {
                if let Err(e) = api::connect_wlan(ssid.clone(), username, psk).await {
                    error!("connect_wlan: {e}");
                    fail_wlan_connect(ssid, e.to_string());
                }
            });
        });

    ui.global::<WlanStatus>().on_forget(move |ssid| {
        info!("Wlan forget request by gui! {:?}", ssid);
        api::forget_wlan(ssid.into());
    });

    let eth = ui.global::<EthernetStatus>();
    eth.on_refresh_lease(|| {
        let expiry = CACHE.lock().unwrap().lease_expiry_usec;
        update_ethernet_status(move |cur_state| {
            cur_state.status.lease_remaining_secs = lease_remaining_secs(expiry);
        });
    });
    eth.on_renew_lease(|| {
        // The new lease comes back as an ethernet_state update.
        api::act(
            "renew_dhcp_lease",
            proto::request::Req::RenewDhcpLease(Default::default()),
        );
    });

    let usb = ui.global::<UsbStatus>();
    usb.on_set_function(|function, enabled| {
        // One property for all functions: edit the cached message, so
        // the identity fields go back unchanged.
        let mut c = CACHE.lock().unwrap().usb_config.clone();
        match function.as_str() {
            "keyboard" => c.keyboard = enabled,
            "absolute-mouse" => c.absolute_mouse = enabled,
            "relative-mouse" => c.relative_mouse = enabled,
            "mass-storage" => c.mass_storage = enabled,
            other => return warn!("unknown USB function {other}"),
        }
        if function == "mass-storage" && !enabled {
            // Empty the drive first rather than pull a mounted image
            // out from under the target (a no-op when nothing is in).
            tokio::spawn(async move {
                if virtual_media::eject().await.is_ok() {
                    api::set_property(Prop::UsbConfig(c));
                }
            });
            return;
        }
        api::set_property(Prop::UsbConfig(c));
    });
    usb.on_set_jiggler(|enabled| {
        let mut j = CACHE.lock().unwrap().jiggler.clone();
        j.enabled = enabled;
        // Never set up from the web: start with its "Standard" preset.
        if enabled && j.schedule_crontab.is_empty() {
            j.inactivity_limit_seconds = 60;
            j.jitter_percentage = 25;
            j.schedule_crontab = "0 * * * * *".into();
        }
        api::set_property(Prop::Jiggler(j));
    });

    g.on_reboot_loader(|| {
        utils::reboot(Some("loader"));
    });

    g.on_reboot(|| {
        utils::reboot(None);
    });

    g.on_factory_reset(|| {
        utils::factory_reset();
    });

    g.on_clear_config(|| {
        utils::clear_config();
    });

    virtual_media::init(&ui);

    // Opening the page drops unsaved edits: re-fill the form from the
    // last pushed value.
    ui.global::<EthernetStatus>().on_refresh_settings(|| {
        let config = CACHE.lock().unwrap().network_config.clone();
        apply_network_config(config);
    });

    ui.global::<NetworkSharingStatus>().on_open_page(|| {
        // The sharing state is already live in NetworkSharingStatus (it
        // reduces from network_config); only pick the sub-page and go.
        let mode = CACHE.lock().unwrap().network_config.sharing_mode();
        let Some(ui) = WINDOW.get().unwrap().upgrade() else {
            return;
        };
        let global = ui.global::<GlobalState>();
        global.set_network_sharing_page(sharing_mode_to_page(mode));
        global.set_page(ActivePage::NetworkSharingPage);
    });

    ui.global::<NetworkSharingStatus>()
        .on_set_enabled(|enabled| {
            set_network_sharing_enabled(enabled);
        });

    // Same for the WLAN form.
    ui.global::<WlanStatus>().on_refresh_ap_settings(|| {
        let config = CACHE.lock().unwrap().wlan_config.clone();
        apply_wlan_config(config);
    });

    ui.global::<WlanForm>().on_apply_ap_settings(|| {
        apply_wlan_ap_settings();
    });

    ui.global::<WlanStatus>().on_generate_ap_qrcode(|| {
        generate_ap_qrcode();
    });

    g.on_validate_ip(|ip, is_cidr| {
        // if is_cidr is true, ip is in CIDR format (xxx.xxx.xxx.xxx/xx)
        // if is_cidr is false, ip is in normal format (xxx.xxx.xxx.xxx)
        if is_cidr {
            leafkvm_common::utils::parse_ip_cidr(ip.as_str()).is_ok()
        } else {
            ip.parse::<Ipv4Addr>().is_ok()
        }
    });

    g.on_validate_ip_list(|ip_list| {
        let ips: Vec<&str> = ip_list.split(',').map(|s| s.trim()).collect();
        for ip in ips {
            if !ip.is_empty() && ip.parse::<Ipv4Addr>().is_err() {
                return false;
            }
        }
        true
    });

    ui.global::<EthernetForm>().on_apply_settings(|| {
        apply_ethernet_settings();
    });

    // Computed live but never pushed: the hostname and MACs can change at
    // runtime, so re-read it whenever the info page opens.
    ui.global::<SystemStatus>().on_refresh_static(|| {
        api::request_property(Prop::SystemStaticInfo(Default::default()));
    });

    {
        let ui_weak = ui.as_weak();
        ui.global::<SystemStatus>().on_load_licenses(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let lines = load_license_lines();
            ui.global::<SystemStatus>()
                .set_license_lines(slint::ModelRc::new(slint::VecModel::from(lines)));
        });
    }

    {
        let ui_weak = ui.as_weak();
        ui.global::<SystemStatus>().on_clear_licenses(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            ui.global::<SystemStatus>()
                .set_license_lines(slint::ModelRc::new(
                    slint::VecModel::<slint::SharedString>::default(),
                ));
        });
    }

    ui.global::<SystemStatus>().on_refresh_metrics(|| {
        api::request_property(Prop::SystemMetrics(Default::default()));
    });

    ui.global::<SystemStatus>().on_refresh_time(|| {
        api::request_property(Prop::SystemTime(Default::default()));
    });

    ui.global::<VideoStatus>().on_set_input_mode(|mode| {
        set_input_mode(&mode);
    });

    let remote = ui.global::<RemoteAccessStatus>();
    remote.on_tailscale_enable_service(|| {
        api::set_tailscale_enabled(true);
    });
    remote.on_tailscale_login({
        let ui = ui.as_weak();
        move |server| {
            let Some(ui) = ui.upgrade() else {
                return;
            };
            let target = if server.is_empty() {
                String::new()
            } else {
                match normalize_login_server(&server) {
                    Ok(url) => url,
                    Err(e) => {
                        warn!("Tailscale login server {server:?} not used: {e}");
                        return;
                    }
                }
            };
            let ts = ui.global::<RemoteAccessStatus>().get_remote().tailscale;
            let prefs = ts.has_prefs.then_some((ts.accept_routes, ts.accept_dns));
            let args = tailscale_login_args(&target, &ts.login_server, prefs);
            start_tailscale_command("login", args, false);
        }
    });
    remote.on_tailscale_check_server(|server| match normalize_login_server(&server) {
        Ok(_) => "".into(),
        Err(e) => e.into(),
    });
    remote.on_tailscale_up(|| {
        start_tailscale_command("up", vec!["up".into()], false);
    });
    remote.on_tailscale_down(|| {
        start_tailscale_command("down", vec!["down".into()], false);
    });
    remote.on_tailscale_logout(|| {
        start_tailscale_command("logout", vec!["logout".into()], false);
    });
    remote.on_tailscale_set_accept_routes(|enabled| {
        start_tailscale_command(
            "set",
            vec!["set".into(), format!("--accept-routes={enabled}")],
            true,
        );
    });
    remote.on_tailscale_set_accept_dns(|enabled| {
        start_tailscale_command(
            "set",
            vec!["set".into(), format!("--accept-dns={enabled}")],
            true,
        );
    });
    remote.on_tailscale_start_install(|source| {
        let src = if source.as_str() == "cdn" {
            proto::TailscaleDownloadSource::LeafkvmCdn
        } else {
            proto::TailscaleDownloadSource::Official
        };
        tokio::spawn(async move {
            if let Err(e) = api::start_tailscale_install(src).await {
                error!("failed to start tailscale install: {e}");
                let err_msg = e.to_string();
                update_remote_access_status(move |cur_state| {
                    cur_state.tailscale_install = TailscaleInstallState {
                        phase: "failed".into(),
                        version: "".into(),
                        progress: -1.0,
                        detail: "".into(),
                        error: err_msg.into(),
                    };
                });
            }
        });
    });
    remote.on_tailscale_cancel_install(|| {
        api::cancel_vpn_install();
    });
    remote.on_tailscale_cancel_command(|| {
        cancel_tailscale_command();
    });
    remote.on_tailscale_dismiss_command(|| {
        dismiss_tailscale_command();
    });

    ui.on_rustdesk_connection_action(|approve| {
        let window = WINDOW.get().unwrap().upgrade().unwrap();
        let conn_id = window
            .global::<RemoteAccessStatus>()
            .get_remote()
            .rustdesk_connection_id;
        api::rustdesk_cm_action(conn_id, approve);
    });

    ui.on_manual_auth_action(|approve, tier| {
        let window = WINDOW.get().unwrap().upgrade().unwrap();
        let request_id = window.global::<ManualAuthStatus>().get_pending().request_id;
        api::manual_auth_decision(request_id as u32, approve, tier.into());
    });

    let auth = ui.global::<AuthStatus>();
    auth.on_set_open_access(|on| write_auth_settings(|a| a.open_access = on));
    auth.on_set_approval(|on| write_auth_settings(|a| a.approval_off = !on));
    auth.on_set_password(|tier, password| save_auth_password(tier, Some(password)));
    auth.on_remove_password(|tier| save_auth_password(tier, None));

    tokio::spawn(async move {
        let backend_proxy = BACKEND_PROXY.get().unwrap();
        let mut events = backend_proxy.subscribe_special_event();
        loop {
            use leafkvm_common::SpecialEvent::*;
            let event = events.recv().await;
            if matches!(event, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                break;
            }
            let Some(ui) = WINDOW.get() else { break };
            let _ = ui.upgrade_in_event_loop(move |ui| {
                match event {
                    Ok(PhysicalButtonPressed(0)) => {
                        println!("PhysicalButtonPressed");
                        ui.set_button_pressed(true);
                    }
                    Ok(PhysicalButtonReleased(0)) => {
                        println!("PhysicalButtonReleased");
                        ui.set_button_pressed(false);
                    }
                    _ => { /* Ignore other events for now */ }
                }
            });
        }
    });

    // The daemon-owned statuses are excluded from the burst and from
    // change broadcasts; keep them fresh on the same 1 s cadence the old
    // GUI polled at.
    tokio::spawn(async move {
        loop {
            if api::is_connected() {
                request_on_demand();
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    });

    ui.run()?;
    Ok(())
}

fn load_license_lines() -> Vec<slint::SharedString> {
    use std::io::Read as _;

    let raw = (|| -> Option<String> {
        for path in [
            "/usr/share/leafkvm-frontend/LICENSES.txt.gz",
            "/usr/share/leafkvm-frontend/LICENSES.txt",
        ] {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            if path.ends_with(".gz") {
                let mut dec = flate2::read::GzDecoder::new(&bytes[..]);
                let mut text = String::new();
                if dec.read_to_string(&mut text).is_ok() {
                    return Some(text);
                }
            } else if let Ok(text) = String::from_utf8(bytes) {
                return Some(text);
            }
        }
        None
    })()
    .unwrap_or_else(|| {
        "LeafKVM Open-Source Licenses\nhttps://github.com/leafkvm/controller\n(LICENSES.txt not found on device)".to_string()
    });

    const MAX_COLS: usize = 80;
    let mut out = Vec::new();
    for src_line in raw.lines() {
        let trimmed = src_line.trim_end();
        if trimmed.is_empty() {
            out.push(slint::SharedString::new());
            continue;
        }
        let mut rest = trimmed;
        while rest.chars().count() > MAX_COLS {
            let byte_limit = rest
                .char_indices()
                .nth(MAX_COLS)
                .map(|(idx, _)| idx)
                .unwrap_or(rest.len());
            let split_at = rest[..byte_limit]
                .rfind(char::is_whitespace)
                .filter(|&i| i > 0)
                .unwrap_or(byte_limit);
            out.push(slint::SharedString::from(rest[..split_at].trim_end()));
            rest = rest[split_at..].trim_start();
        }
        if !rest.is_empty() {
            out.push(slint::SharedString::from(rest));
        }
    }
    out
}

#[cfg(test)]
mod tailscale_login_tests {
    use super::*;

    #[test]
    fn typed_servers_are_normalized() {
        assert_eq!(
            normalize_login_server(" hs.example.com/ "),
            Ok("https://hs.example.com".into())
        );
        assert_eq!(
            normalize_login_server("http://10.0.0.2:8080"),
            Ok("http://10.0.0.2:8080".into())
        );
        assert_eq!(
            normalize_login_server("https://hs.example.com/base/"),
            Ok("https://hs.example.com/base".into())
        );
        assert_eq!(normalize_login_server("  "), Err("empty"));
        assert_eq!(
            normalize_login_server("ftp://hs.example.com"),
            Err("invalid")
        );
        assert_eq!(normalize_login_server("https://"), Err("invalid"));
        assert_eq!(normalize_login_server("https://:443"), Err("invalid"));
        assert_eq!(normalize_login_server("hs.example .com"), Err("invalid"));
    }

    #[test]
    fn official_server_names() {
        assert_eq!(custom_login_server(""), "");
        assert_eq!(
            custom_login_server("https://controlplane.tailscale.com"),
            ""
        );
        assert_eq!(custom_login_server("https://login.tailscale.com/"), "");
        assert_eq!(
            custom_login_server("https://hs.example.com"),
            "https://hs.example.com"
        );
        assert_eq!(
            login_server_host("https://hs.example.com:8443/base"),
            "hs.example.com:8443"
        );
    }

    #[test]
    fn official_keeps_up_custom_logs_in() {
        assert_eq!(tailscale_login_args("", "", Some((true, false))), ["up"]);
        assert_eq!(
            tailscale_login_args("https://login.tailscale.com/", "", None),
            ["up"]
        );
        assert_eq!(
            tailscale_login_args("https://hs.example.com", "https://hs.example.com", None),
            ["login", "--login-server=https://hs.example.com"]
        );
        assert_eq!(
            tailscale_login_args("https://hs.example.com", "", Some((true, false))),
            [
                "login",
                "--login-server=https://hs.example.com",
                "--accept-routes=true",
                "--accept-dns=false"
            ]
        );
        assert_eq!(
            tailscale_login_args("", "https://hs.example.com", None),
            ["login", "--login-server=https://controlplane.tailscale.com"]
        );
    }
}
