// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The HDMI-to-CSI bridge daemon (hd2csi built with its `dbus` feature) on
//! the system bus: `org.leafkvm.Bridge`, object `/org/leafkvm/Bridge`,
//! interface `org.leafkvm.Bridge1` (the contract is the doc comment of
//! hd2csi's `src/bus.rs`).
//!
//! One supervised task ([`run`]) mirrors the bridge into a watch channel
//! ([`subscribe`]): its `Video` report (with a sequence number), `Audio` and
//! `Status`, driven by `PropertiesChanged` and `NameOwnerChanged` signals,
//! never polled. The daemon keeps no state across restarts (a restart resets
//! the chip), so whenever an instance appears this task hands it the
//! receiver configuration ([`set_receiver`]) and the EDID the server owns
//! ([`apply_edid`]) before reading its properties.
//!
//! The capture source acknowledges each report with [`set_streaming`] once
//! the receiver is set up for it: the bridge sends nothing for a report that
//! was not acknowledged, so the receiver always starts first.

use std::sync::Arc;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use color_eyre::eyre::{self, WrapErr as _};
use dbus::arg::{prop_cast, AppendAll, PropMap};
use dbus::message::MatchRule;
use dbus::nonblock::{Proxy, SyncConnection};
use futures_util::StreamExt as _;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

const NAME: &str = "org.leafkvm.Bridge";
const PATH: &str = "/org/leafkvm/Bridge";
const IFACE: &str = "org.leafkvm.Bridge1";
const ERR_STALE: &str = "org.leafkvm.Bridge1.Error.Stale";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Every call is a few lines in the daemon's main loop (one tick, <= 10 ms).
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Video {
    /// +1 on every change of the report; [`set_streaming`] names it.
    pub sequence: u32,
    pub present: bool,
    pub width: u32,
    pub height: u32,
    /// Hz.
    pub pixel_clock: u64,
    pub h_total: u32,
    pub v_total: u32,
    pub h_front_porch: u32,
    pub h_sync: u32,
    pub h_back_porch: u32,
    pub v_front_porch: u32,
    pub v_sync: u32,
    pub v_back_porch: u32,
    pub h_sync_positive: bool,
    pub v_sync_positive: bool,
    pub interlaced: bool,
    /// The AVI InfoFrame's pixel repetition factor: every pixel is on the
    /// wire this often; the sizes and clock above are the wire's. 1 (or 0
    /// from a bridge without it) for none.
    pub pixel_repetition: u32,
    /// rgb, yuv444, yuv422 or yuv420.
    pub encoding: String,
    /// CSI-2 data type.
    pub data_type: u32,
    pub virtual_channel: u32,
    pub lanes: u32,
    /// bit/s per lane.
    pub lane_rate: u64,
    /// V4L2 `v4l2_quantization` / `v4l2_colorspace` values.
    pub quantization: u32,
    pub colorspace: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Audio {
    pub present: bool,
    /// Hz.
    pub sample_rate: u32,
}

/// How far the bridge's receiver got (`HDMI_CSI_RX_*` / `HDMI_CSI_ERR_*`
/// values, the proto's `VideoInputStage` / `VideoInputFailure`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Status {
    pub stage: u32,
    pub last_failure: u32,
    pub failure_count: u32,
}

/// The bridge as last seen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// A bridge instance owns the name.
    pub present: bool,
    /// +1 for every instance that appeared; a new one starts from scratch
    /// (no EDID, streaming off, chip reset).
    pub instance: u64,
    pub video: Video,
    pub audio: Audio,
    pub status: Status,
}

static STATE: LazyLock<watch::Sender<State>> = LazyLock::new(|| watch::channel(State::default()).0);
/// The EDID the bridge should present, and whether [`run`] already
/// configured the current instance (then [`apply_edid`] sends it itself).
/// One lock for both, so an EDID set while an instance appears is sent by
/// one side or the other.
struct EdidSlot {
    /// Empty: none; None until the EDID applier first resolved one.
    payload: Option<Vec<u8>>,
    bridge_up: bool,
}
static EDID: Mutex<EdidSlot> = Mutex::new(EdidSlot {
    payload: None,
    bridge_up: false,
});
/// (lanes, maximum lane rate in bit/s) of the receiver; None until the
/// capture source read them.
static RECEIVER: LazyLock<watch::Sender<Option<(u32, u64)>>> =
    LazyLock::new(|| watch::channel(None).0);

pub fn subscribe() -> watch::Receiver<State> {
    STATE.subscribe()
}

/// The receiver's lanes and maximum lane rate (from rk-vicap `GET_CAPS`),
/// sent to every bridge instance.
pub fn set_receiver(lanes: u32, max_lane_rate: u64) {
    RECEIVER.send_replace(Some((lanes, max_lane_rate)));
}

async fn call<B: AppendAll>(method: &str, body: B) -> Result<(), dbus::Error> {
    let conn = crate::sys::dbus::system_bus()
        .await
        .map_err(|e| dbus::Error::new_failed(&format!("{e:#}")))?;
    Proxy::new(NAME, PATH, CALL_TIMEOUT, conn.clone())
        .method_call(IFACE, method, body)
        .await
}

/// Present `payload` as the EDID (empty: none, hot-plug low). With an EDID,
/// hot-plug is first held low for `pulse` so the source re-reads it. The
/// EDID is also kept for the next bridge instance; without a bridge on the
/// bus this only keeps it.
pub async fn apply_edid(payload: &[u8], pulse: Duration) -> eyre::Result<()> {
    let bridge_up = {
        let mut slot = EDID.lock().unwrap();
        slot.payload = Some(payload.to_vec());
        slot.bridge_up
    };
    if !bridge_up {
        info!("bridge not on the bus; the EDID is sent when it appears");
        return Ok(());
    }
    if !payload.is_empty() {
        // Best effort: the set that follows raises hot-plug either way.
        if let Err(e) = call("SetEdid", (Vec::<u8>::new(),)).await {
            warn!("clearing the EDID before reapply failed: {e}");
        }
        tokio::time::sleep(pulse).await;
    }
    call("SetEdid", (payload,)).await.wrap_err("SetEdid")?;
    Ok(())
}

#[derive(Debug)]
pub enum StreamingError {
    /// A newer report than `sequence` exists (it is on its way).
    Stale,
    Failed(dbus::Error),
}

/// Start (or stop) the bridge's output of the stream described by report
/// `sequence`; the receiver must be ready for it.
pub async fn set_streaming(on: bool, sequence: u32) -> Result<(), StreamingError> {
    match call("SetStreaming", (on, sequence)).await {
        Ok(_) => Ok(()),
        Err(e) if e.name() == Some(ERR_STALE) => Err(StreamingError::Stale),
        Err(e) => Err(StreamingError::Failed(e)),
    }
}

type Dict = PropMap;

fn get<T: Default + Clone + 'static>(m: &Dict, k: &str) -> T {
    prop_cast::<T>(m, k).cloned().unwrap_or_default()
}

impl Video {
    fn from_dict(m: &Dict) -> Video {
        Video {
            sequence: get(m, "sequence"),
            present: get(m, "present"),
            width: get(m, "width"),
            height: get(m, "height"),
            pixel_clock: get(m, "pixel_clock"),
            h_total: get(m, "h_total"),
            v_total: get(m, "v_total"),
            h_front_porch: get(m, "h_front_porch"),
            h_sync: get(m, "h_sync"),
            h_back_porch: get(m, "h_back_porch"),
            v_front_porch: get(m, "v_front_porch"),
            v_sync: get(m, "v_sync"),
            v_back_porch: get(m, "v_back_porch"),
            h_sync_positive: get(m, "h_sync_positive"),
            v_sync_positive: get(m, "v_sync_positive"),
            interlaced: get(m, "interlaced"),
            pixel_repetition: get(m, "pixel_repetition"),
            encoding: get(m, "encoding"),
            data_type: get(m, "data_type"),
            virtual_channel: get(m, "virtual_channel"),
            lanes: get(m, "lanes"),
            lane_rate: get(m, "lane_rate"),
            quantization: get(m, "quantization"),
            colorspace: get(m, "colorspace"),
        }
    }
}

/// Apply changed properties (each an `a{sv}`) to `state`. A `Video` report
/// older than the current one (a signal queued before the `GetAll` reply)
/// is ignored.
fn apply_props(state: &mut State, props: &Dict) {
    if let Some(m) = prop_cast::<Dict>(props, "Video") {
        let video = Video::from_dict(m);
        let age = state.video.sequence.wrapping_sub(video.sequence);
        if age == 0 || age > u32::MAX / 2 || state.video == Video::default() {
            state.video = video;
        } else {
            debug!("bridge: ignoring old video report {}", video.sequence);
        }
    }
    if let Some(m) = prop_cast::<Dict>(props, "Audio") {
        state.audio = Audio {
            present: get(m, "present"),
            sample_rate: get(m, "sample_rate"),
        };
    }
    if let Some(m) = prop_cast::<Dict>(props, "Status") {
        state.status = Status {
            stage: get(m, "stage"),
            last_failure: get(m, "last_failure"),
            failure_count: get(m, "failure_count"),
        };
    }
}

async fn configure(receiver: Option<(u32, u64)>) {
    if let Some((lanes, rate)) = receiver {
        if let Err(e) = call("Configure", (lanes, rate)).await {
            warn!("bridge Configure({lanes}, {rate}) failed: {e}");
        }
    }
    let edid = {
        let mut slot = EDID.lock().unwrap();
        slot.bridge_up = true;
        slot.payload.clone()
    };
    if let Some(edid) = edid {
        match call("SetEdid", (edid.as_slice(),)).await {
            Ok(_) => info!("bridge: EDID re-sent ({} bytes)", edid.len()),
            Err(e) => warn!("bridge SetEdid failed: {e}"),
        }
    }
}

async fn get_all(conn: &Arc<SyncConnection>) -> Result<Dict, dbus::Error> {
    let (all,) = Proxy::new(NAME, PATH, CALL_TIMEOUT, conn.clone())
        .method_call(PROPERTIES, "GetAll", (IFACE,))
        .await?;
    Ok(all)
}

pub async fn run(shutdown: CancellationToken) -> eyre::Result<()> {
    let conn = crate::sys::dbus::system_bus().await?;
    let owners = MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged")
        .with_strict_sender("org.freedesktop.DBus");
    let (_owners, mut owners) = conn.add_match(owners).await?.msg_stream();
    let props = MatchRule::new_signal(PROPERTIES, "PropertiesChanged")
        .with_sender(NAME)
        .with_path(PATH);
    let (_props, mut props) = conn.add_match(props).await?.msg_stream();
    let mut receiver = RECEIVER.subscribe();

    // The instance that owns the name now (the signal streams are set up
    // first, so no change is missed).
    let dbus = Proxy::new(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        CALL_TIMEOUT,
        conn.clone(),
    );
    let mut owner = dbus
        .method_call::<(String,), _, _, _>("org.freedesktop.DBus", "GetNameOwner", (NAME,))
        .await
        .ok()
        .map(|(n,)| n);
    let mut instance = 0;
    let mut appeared = owner.is_some();

    loop {
        if appeared {
            appeared = false;
            instance += 1;
            info!("bridge instance {instance} on the bus ({owner:?})");
            let value = *receiver.borrow_and_update();
            configure(value).await;
            let mut state = State {
                present: true,
                instance,
                ..Default::default()
            };
            match get_all(conn).await {
                Ok(all) => apply_props(&mut state, &all),
                Err(e) => warn!("bridge GetAll failed: {e}"),
            }
            STATE.send_replace(state);
        }
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            msg = owners.next() => {
                let msg = msg.ok_or_else(|| eyre::eyre!("D-Bus signal stream ended"))?;
                let (name, _, new): (String, String, String) = msg.read3()?;
                if name != NAME {
                    continue;
                }
                let new = (!new.is_empty()).then_some(new);
                if new == owner {
                    continue;
                }
                owner = new;
                if owner.is_some() {
                    appeared = true;
                } else {
                    info!("bridge left the bus");
                    EDID.lock().unwrap().bridge_up = false;
                    STATE.send_modify(|s| {
                        *s = State {
                            instance: s.instance,
                            ..Default::default()
                        }
                    });
                }
            }
            msg = props.next() => {
                let msg = msg.ok_or_else(|| eyre::eyre!("D-Bus signal stream ended"))?;
                // A signal of an earlier instance, or of the new one before
                // its NameOwnerChanged (its GetAll covers that).
                if msg.sender().as_deref() != owner.as_deref() {
                    continue;
                }
                let Ok((iface, changed, _)) = msg.read3::<String, Dict, Vec<String>>() else {
                    continue;
                };
                if iface != IFACE {
                    continue;
                }
                STATE.send_if_modified(|s| {
                    let before = s.clone();
                    apply_props(s, &changed);
                    *s != before
                });
            }
            changed = receiver.changed() => {
                if changed.is_err() {
                    return Ok(()); // static sender; unreachable
                }
                let value = *receiver.borrow_and_update();
                if let (Some((lanes, rate)), Some(_)) = (value, &owner) {
                    if let Err(e) = call("Configure", (lanes, rate)).await {
                        warn!("bridge Configure({lanes}, {rate}) failed: {e}");
                    }
                }
            }
        }
    }
}
