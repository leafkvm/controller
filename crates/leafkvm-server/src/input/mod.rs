// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-to-guest HID input.
//!
//! Reports are fire-and-forget `ClientMessage.input` frames (input.proto)
//! and can arrive on any ClientMessage transport, but clients are meant
//! to keep them off the request/property session: a dedicated WebSocket
//! channel (GET /api/ws?channel=input) or, over WebRTC, client-created
//! data channels labeled `input*` — typically one reliable-ordered channel
//! for keyboard + relative mouse and one unordered/no-retransmit channel
//! for absolute mouse, whose stale packets are better lost than replayed.
//!
//! Every path funnels through a per-connection [`Source`] into the one
//! [`run`] task, which is the single writer of the guest keyboard: it
//! owns the down-state bookkeeping, the keepalive watchdog, macro
//! playback writes, and the `keys_down_state` / `keyboard_led_state`
//! property broadcasts.
//!
//! Stuck keys are guarded against in three ways:
//!   - Keepalive: clients holding keys re-send state every 100 ms; after
//!     250 ms of silence all keys release and are latched until a report
//!     arrives without them.
//!   - Disconnect: dropping the [`Source`] that last wrote keyboard state
//!     releases all keys.
//!   - Shutdown: [`run`] releases the keyboard before exiting.
//!
//! Macro playback is exempt from keepalive and disconnect latching.

pub mod jiggler;
mod keymap;
mod layouts;
pub(crate) mod macros;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use color_eyre::eyre;
use leafkvm_common::proto::{self, input_report::Report};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::properties::{Bus, PropertySource, Registry};
use crate::usb;

/// How long the client may go silent while holding keys before the state
/// is treated as stale. The client re-sends every 100 ms, so this allows
/// one lost or late report before acting.
const KEEPALIVE_TIMEOUT: Duration = Duration::from_millis(250);

enum Cmd {
    Report(u64, proto::InputReport),
    /// A [`Source`] dropped; release keys if it was the last keyboard
    /// writer.
    Gone(u64),
    /// A keyboard write from macro playback, tagged with the run's
    /// generation (see [`MacroSlot`]).
    MacroWrite(u64, KeysDown),
    MacroMouse(u64, MacroMouse),
    CancelMacro,
    FinishMacro(u64, tokio::sync::oneshot::Sender<()>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MacroMouse {
    Absolute(i32, i32, u8),
    Relative(i32, i32, u8),
    Wheel(i32, i32, bool),
    Release,
}

fn macro_mouse_allowed(owner: u64, cancelled: bool, generation: u64, report: MacroMouse) -> bool {
    owner == generation && (!cancelled || matches!(report, MacroMouse::Release))
}

fn release_macro_mouse(position: Option<(i32, i32)>) {
    if let Some((x, y)) = position {
        usb::hid_reports().write_abs_mouse(x, y, 0);
    }
    usb::hid_reports().write_rel_mouse(0, 0, 0);
}

static CMD_TX: OnceLock<mpsc::Sender<Cmd>> = OnceLock::new();
static CMD_RX: Mutex<Option<mpsc::Receiver<Cmd>>> = Mutex::new(None);
static NEXT_SOURCE_ID: AtomicU64 = AtomicU64::new(1);

/// Which keys the guest currently has held down; mirrored to clients so
/// a reconnecting frontend renders the correct key highlighting.
static KEYS_DOWN: Mutex<KeysDown> = Mutex::new(KeysDown::RELEASED);

/// Guest-driven lock LEDs, mirrored from [`usb::subscribe_keyboard_led`].
static KEYBOARD_LED: LazyLock<Mutex<proto::KeyboardLedState>> = LazyLock::new(Default::default);

/// When input last arrived from any client; the mouse jiggler uses this
/// to decide whether the user is idle.
static LAST_ACTIVITY: LazyLock<Mutex<Instant>> = LazyLock::new(|| Mutex::new(Instant::now()));

/// The one macro that may be running. Claimed synchronously by
/// [`start_macro`] so two concurrent requests cannot both start.
static MACRO: Mutex<Option<MacroSlot>> = Mutex::new(None);
static NEXT_MACRO_GENERATION: AtomicU64 = AtomicU64::new(1);

struct MacroSlot {
    /// Distinguishes runs so a cancelled run's trailing write cannot
    /// clobber the keys of the run that replaced it.
    generation: u64,
    cancel: CancellationToken,
    paused: watch::Sender<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct KeysDown {
    modifier: u8,
    keys: [u8; 6],
}

impl KeysDown {
    const RELEASED: KeysDown = KeysDown {
        modifier: 0,
        keys: [0; 6],
    };

    fn is_released(&self) -> bool {
        *self == Self::RELEASED
    }

    fn to_proto(self) -> proto::KeysDownState {
        proto::KeysDownState {
            modifier: self.modifier as u32,
            keys: self.keys.to_vec(),
        }
    }
}

/// One connection's handle for submitting input. Dropping it (transport
/// disconnect) releases any keys this source left held.
pub struct Source {
    id: u64,
}

impl Source {
    #[allow(clippy::new_without_default)] // construction has a side effect contract
    pub fn new() -> Self {
        Self {
            id: NEXT_SOURCE_ID.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Fire-and-forget, like the wire contract: a report the congested
    /// handler cannot take is dropped, never queued behind a stall.
    pub fn submit(&self, report: proto::InputReport) {
        let Some(tx) = CMD_TX.get() else { return }; // before init: startup race, drop
        if tx.try_send(Cmd::Report(self.id, report)).is_err() {
            debug!("input handler congested, dropping report");
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let Some(tx) = CMD_TX.get() else { return };
        match tx.try_send(Cmd::Gone(self.id)) {
            Ok(()) => {}
            // The handler stopped, which only happens at shutdown, and it
            // releases the keyboard on its way out. Nothing to clean up.
            Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                warn!("input handler congested, dropped a disconnect cleanup");
            }
        }
    }
}

pub fn last_activity() -> Instant {
    *LAST_ACTIVITY.lock().unwrap()
}

pub(crate) fn record_activity() {
    *LAST_ACTIVITY.lock().unwrap() = Instant::now();
}

// ---- Macro control (called from dispatch) ----------------------------------

pub async fn run_macro(
    bus: &Bus,
    request: proto::RunMacroRequest,
    connection: Option<&CancellationToken>,
    outgoing: Option<mpsc::Sender<Vec<u8>>>,
) -> Result<proto::RunMacroResponse, String> {
    if request.dry_run {
        let (_, script) = macro_source(request.source)?;
        return Ok(match macros::validate(&script).await {
            Ok(()) => proto::RunMacroResponse::default(),
            Err(error) => proto::RunMacroResponse {
                execution_id: String::new(),
                line: error.line(),
                error: error.to_string(),
            },
        });
    }

    Ok(proto::RunMacroResponse {
        execution_id: start_macro(bus, request, connection, outgoing)?,
        ..Default::default()
    })
}

fn macro_source(
    source: Option<proto::run_macro_request::Source>,
) -> Result<(String, Vec<u8>), String> {
    use proto::run_macro_request::Source as MacroSource;

    match source {
        Some(MacroSource::Path(path)) => {
            if !path.starts_with("macros/") || !path.ends_with(".rhai") {
                return Err("stored macro path must be macros/*.rhai".into());
            }
            let script = crate::files::read_all(&path, macros::MAX_SOURCE_BYTES)
                .map_err(|e| format!("{}: {}", e.message, e.detail))?;
            let name = std::path::Path::new(&path)
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("Macro")
                .to_string();
            Ok((name, script))
        }
        Some(MacroSource::Script(script)) => {
            macros::check_source_size(script.len()).map_err(|error| error.to_string())?;
            Ok((String::new(), script))
        }
        None => Err("neither a macro path nor script".into()),
    }
}

fn start_macro(
    bus: &Bus,
    request: proto::RunMacroRequest,
    connection: Option<&CancellationToken>,
    outgoing: Option<mpsc::Sender<Vec<u8>>>,
) -> Result<String, String> {
    let (name, script) = macro_source(request.source)?;

    let cancel = connection
        .map(CancellationToken::child_token)
        .unwrap_or_default();
    let (paused, pause_rx) = watch::channel(false);
    let generation = {
        let mut slot = MACRO.lock().unwrap();
        if slot.is_some() {
            return Err("a macro is already running".into());
        }
        if cancel.is_cancelled() || CMD_TX.get().is_some_and(mpsc::Sender::is_closed) {
            return Err("input connection is closed".into());
        }
        let generation = NEXT_MACRO_GENERATION.fetch_add(1, Ordering::Relaxed);
        *slot = Some(MacroSlot {
            generation,
            cancel: cancel.clone(),
            paused,
        });
        generation
    };

    let execution_id = generation.to_string();
    let meta = proto::MacroEvent {
        execution_id: execution_id.clone(),
        phase: proto::MacroPhase::Unspecified as i32,
        name,
        paste: request.paste,
        error: String::new(),
        ..Default::default()
    };
    let Some(tx) = CMD_TX.get().cloned() else {
        *MACRO.lock().unwrap() = None;
        return Err("input subsystem is not running".into());
    };
    tokio::spawn(macros::play(
        script,
        meta,
        generation,
        bus.clone(),
        tx,
        cancel,
        pause_rx,
        outgoing,
    ));
    Ok(execution_id)
}

/// Idempotently pause or resume macro playback; takes effect at the next macro step.
/// One keyboard layout's typing table as JSON, for the web UI (see
/// [`layouts::Layout::json`]); `None` for an id without a table.
pub fn layout_json(id: &str) -> Option<&'static str> {
    layouts::get(id).map(|layout| layout.json())
}

pub fn set_macro_paused(paused: bool) {
    if let Some(slot) = MACRO.lock().unwrap().as_ref() {
        slot.paused.send_replace(paused);
    }
}

/// Cancel the running macro. Succeeds when nothing is running.
pub fn cancel_macro() {
    let Some(tx) = CMD_TX.get() else { return };
    // Through the handler rather than straight to the token: the release
    // write must serialize with every other guest write.
    match tx.try_send(Cmd::CancelMacro) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Closed(_)) => {} // shutting down
        Err(mpsc::error::TrySendError::Full(_)) => {
            warn!("input handler congested, dropped a macro cancel");
        }
    }
}

/// Clears the slot at the end of a run. No-op if a newer run already
/// owns it (this one was cancelled and replaced).
fn finish_macro(generation: u64) {
    let mut slot = MACRO.lock().unwrap();
    if slot.as_ref().is_some_and(|s| s.generation == generation) {
        *slot = None;
    }
}

// ---- Properties ------------------------------------------------------------

struct KeysDownSource;

impl PropertySource for KeysDownSource {
    fn number(&self) -> u32 {
        proto::property::Prop::KeysDownState(Default::default()).number()
    }
    fn current(&self) -> Option<proto::property::Prop> {
        Some(proto::property::Prop::KeysDownState(
            KEYS_DOWN.lock().unwrap().to_proto(),
        ))
    }
}

struct KeyboardLedSource;

impl PropertySource for KeyboardLedSource {
    fn number(&self) -> u32 {
        proto::property::Prop::KeyboardLedState(Default::default()).number()
    }
    fn current(&self) -> Option<proto::property::Prop> {
        Some(proto::property::Prop::KeyboardLedState(
            *KEYBOARD_LED.lock().unwrap(),
        ))
    }
}

/// One-time setup; must run before [`run`] and before any transport can
/// hand out a [`Source`].
pub fn init(registry: &mut Registry) {
    let (tx, rx) = mpsc::channel(256);
    assert!(CMD_TX.set(tx).is_ok(), "input::init called twice");
    *CMD_RX.lock().unwrap() = Some(rx);
    registry.register(Box::new(KeysDownSource));
    registry.register(Box::new(KeyboardLedSource));
}

// ---- The handler task ------------------------------------------------------

/// Keys and modifiers held back after a keepalive timeout, until the
/// client releases them explicitly.
#[derive(Default)]
struct Latch {
    modifier: u8,
    keys: Vec<u8>,
}

impl Latch {
    fn is_empty(&self) -> bool {
        self.modifier == 0 && self.keys.is_empty()
    }

    /// A key absent from the client's latest report has been released;
    /// drop it from the latch so the next press works.
    fn release_absent(&mut self, requested: &KeysDown) {
        self.keys.retain(|k| requested.keys.contains(k));
        self.modifier &= requested.modifier;
    }

    /// Everything the client asked for, minus what is still latched.
    fn apply(&self, requested: KeysDown) -> KeysDown {
        let mut effective = requested;
        effective.modifier &= !self.modifier;
        for slot in effective.keys.iter_mut() {
            if self.keys.contains(slot) {
                *slot = 0; // 0 = empty slot in a HID keyboard report
            }
        }
        effective
    }

    /// Latch whatever the guest is holding, on a keepalive timeout.
    fn latch(&mut self, held: &KeysDown) {
        self.modifier |= held.modifier;
        for &key in held.keys.iter().filter(|&&k| k != 0) {
            if !self.keys.contains(&key) {
                self.keys.push(key);
            }
        }
    }
}

/// Supervised HID handler task (fatal: without it the KVM cannot type).
pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    let mut rx = CMD_RX
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| eyre::eyre!("input::init must run before input::run"))?;
    let mut led_rx = usb::subscribe_keyboard_led();
    // Source id of the most recent keyboard report; 0 = none.
    let mut last_keyboard_source = 0u64;
    // Armed while client-held keys need a keepalive to stay down.
    let mut deadline: Option<tokio::time::Instant> = None;
    let mut latch = Latch::default();
    let mut macro_mouse_position = None;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                rx.close();
                if let Some(slot) = MACRO.lock().unwrap().as_ref() {
                    slot.cancel.cancel();
                }
                // Leave the guest with nothing held. This is also what
                // lets `Source::drop` treat a closed channel as "nothing
                // left to clean up" rather than a lost release.
                write_keys(&bus, KeysDown::RELEASED);
                release_macro_mouse(macro_mouse_position);
                return Ok(());
            }
            _ = keepalive_expiry(deadline) => {
                let held = *KEYS_DOWN.lock().unwrap();
                warn!(
                    "keyboard keepalive timed out with keys held (modifier {:#04x}), releasing",
                    held.modifier
                );
                latch.latch(&held);
                deadline = None;
                write_keys(&bus, KeysDown::RELEASED);
            }
            cmd = rx.recv() => match cmd {
                Some(Cmd::Report(source, report)) => {
                    handle_report(
                        &bus,
                        source,
                        report,
                        &mut last_keyboard_source,
                        &mut deadline,
                        &mut latch,
                    );
                }
                Some(Cmd::Gone(source)) => {
                    usb::hid_reports().forget_scroll_source(source);
                    if source == last_keyboard_source {
                        last_keyboard_source = 0;
                        deadline = None;
                        // The session that latched is gone; a reconnecting
                        // client's first report is fresh intent.
                        latch = Latch::default();
                        write_keys(&bus, KeysDown::RELEASED);
                    }
                }
                Some(Cmd::MacroWrite(generation, keys)) => {
                    // Cancelled runs may release keys, but queued presses
                    // must not reach the guest after their owner disconnects.
                    let accepted = MACRO.lock().unwrap().as_ref().is_some_and(|s| {
                        s.generation == generation && (!s.cancel.is_cancelled() || keys.is_released())
                    });
                    if accepted {
                        // A macro in flight is activity: the jiggler must
                        // not nudge the mouse in the middle of a paste.
                        record_activity();
                        write_keys(&bus, keys);
                    }
                }
                Some(Cmd::MacroMouse(generation, report)) => {
                    let accepted = MACRO.lock().unwrap().as_ref().is_some_and(|slot| {
                        macro_mouse_allowed(slot.generation, slot.cancel.is_cancelled(), generation, report)
                    });
                    if accepted {
                        record_activity();
                        match report {
                            MacroMouse::Absolute(x, y, buttons) => {
                                macro_mouse_position = Some((x, y));
                                usb::hid_reports().write_abs_mouse(x, y, buttons);
                            }
                            MacroMouse::Relative(dx, dy, buttons) => {
                                // The absolute interface was released before switching.
                                // Reusing its old coordinates on cleanup would jump back.
                                macro_mouse_position = None;
                                usb::hid_reports().write_rel_mouse(dx, dy, buttons);
                            }
                            MacroMouse::Wheel(x, y, relative) => {
                                usb::hid_reports().write_wheel(0, f64::from(x), f64::from(y), false, relative);
                            }
                            MacroMouse::Release => release_macro_mouse(macro_mouse_position),
                        }
                    }
                }
                Some(Cmd::CancelMacro) => {
                    let cancel = MACRO.lock().unwrap().as_ref().map(|s| s.cancel.clone());
                    if let Some(cancel) = cancel {
                        cancel.cancel();
                        // Release immediately; admission remains occupied
                        // until the final release is processed.
                        write_keys(&bus, KeysDown::RELEASED);
                        release_macro_mouse(macro_mouse_position);
                    }
                }
                Some(Cmd::FinishMacro(generation, done)) => {
                    if MACRO.lock().unwrap().as_ref().is_some_and(|s| s.generation == generation) {
                        release_macro_mouse(macro_mouse_position.take());
                        usb::hid_reports().forget_scroll_source(0);
                    }
                    finish_macro(generation);
                    let _ = done.send(());
                }
                None => return Ok(()), // CMD_TX is static; unreachable
            },
            changed = led_rx.changed() => {
                if changed.is_err() {
                    return Ok(()); // sender is static; unreachable
                }
                let led = *led_rx.borrow_and_update();
                let state = proto::KeyboardLedState {
                    num_lock: led.contains(usb::KeyboardLedMask::NumLock),
                    caps_lock: led.contains(usb::KeyboardLedMask::CapsLock),
                    scroll_lock: led.contains(usb::KeyboardLedMask::ScrollLock),
                    compose: led.contains(usb::KeyboardLedMask::Compose),
                    kana: led.contains(usb::KeyboardLedMask::Kana),
                };
                *KEYBOARD_LED.lock().unwrap() = state;
                bus.property(proto::property::Prop::KeyboardLedState(state));
            }
        }
    }
}

async fn keepalive_expiry(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// Guest writes are synchronous and never block (see [`usb::HidReports`]),
/// so the handler never stalls behind the target: one slow or sleeping
/// host cannot back the report queue up.
fn handle_report(
    bus: &Bus,
    source: u64,
    report: proto::InputReport,
    last_keyboard_source: &mut u64,
    deadline: &mut Option<tokio::time::Instant>,
    latch: &mut Latch,
) {
    record_activity();
    match report.report {
        Some(Report::Keyboard(k)) => {
            *last_keyboard_source = source;
            let mut keys = [0u8; 6];
            for (slot, &key) in keys.iter_mut().zip(k.keys.iter()) {
                *slot = key;
            }
            let requested = KeysDown {
                modifier: k.modifier as u8,
                keys,
            };

            if !latch.is_empty() {
                latch.release_absent(&requested);
            }
            let effective = latch.apply(requested);
            *deadline =
                (!effective.is_released()).then(|| tokio::time::Instant::now() + KEEPALIVE_TIMEOUT);
            write_keys(bus, effective);
        }
        Some(Report::AbsMouse(m)) => {
            usb::hid_reports().write_abs_mouse(m.x, m.y, m.buttons as u8);
        }
        Some(Report::RelMouse(m)) => {
            usb::hid_reports().write_rel_mouse(m.dx, m.dy, m.buttons as u8);
        }
        Some(Report::Wheel(w)) => {
            usb::hid_reports().write_wheel(
                source,
                w.wheel_x,
                w.wheel_y,
                w.high_precision,
                w.relative,
            );
        }
        None => {}
    }
}

/// The one path that writes the guest keyboard. Unchanged state is not
/// rewritten — with a 10 Hz keepalive most reports repeat the last one,
/// and the guest gains nothing from seeing them again.
///
/// The mirror in [`KEYS_DOWN`] is exact because the write below cannot be
/// lost to a busy or sleeping host: the kernel function parks the newest
/// report until the host polls it ([`usb::HidReports`]). A release the
/// host has not seen yet is still the next thing it will see.
fn write_keys(bus: &Bus, state: KeysDown) {
    {
        let mut current = KEYS_DOWN.lock().unwrap();
        if *current == state {
            return;
        }
        *current = state;
    }
    usb::hid_reports().write_keyboard(state.modifier, state.keys);
    bus.property(proto::property::Prop::KeysDownState(state.to_proto()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys_down(modifier: u8, keys: [u8; 6]) -> KeysDown {
        KeysDown { modifier, keys }
    }

    #[test]
    fn latch_suppresses_until_explicit_release() {
        let mut latch = Latch::default();
        let held = keys_down(0x02, [0x04, 0, 0, 0, 0, 0]); // shift + A
        latch.latch(&held);

        // The recovered client still claims shift+A: neither reaches the
        // guest.
        latch.release_absent(&held);
        assert_eq!(latch.apply(held), KeysDown::RELEASED);

        // A fresh key alongside the latched ones still gets through.
        let with_b = keys_down(0x02, [0x04, 0x05, 0, 0, 0, 0]);
        latch.release_absent(&with_b);
        assert_eq!(latch.apply(with_b), keys_down(0, [0, 0x05, 0, 0, 0, 0]));

        // Releasing everything clears the latch; the next press works.
        latch.release_absent(&KeysDown::RELEASED);
        assert!(latch.is_empty());
        assert_eq!(latch.apply(held), held);
    }

    #[test]
    fn latch_releases_each_key_independently() {
        let mut latch = Latch::default();
        latch.latch(&keys_down(0x01, [0x04, 0x05, 0, 0, 0, 0]));

        // Client drops A but keeps control and B held.
        let still = keys_down(0x01, [0x05, 0, 0, 0, 0, 0]);
        latch.release_absent(&still);
        assert_eq!(latch.apply(still), KeysDown::RELEASED);

        // A is no longer latched, so pressing it again reaches the guest.
        let again = keys_down(0x01, [0x05, 0x04, 0, 0, 0, 0]);
        latch.release_absent(&again);
        assert_eq!(latch.apply(again), keys_down(0, [0, 0x04, 0, 0, 0, 0]));
    }
}
