// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Moonlight ENet control channel (UDP 47999) and USB Gadget HID input bridge.
//!
//! Uses pure-Rust `tokio-enet` to accept the Moonlight client's control peer,
//! decrypts AES-128-GCM V2 control packets, forwards `IDR_FRAME_REQ` /
//! `InvalidateReferenceFrames` to the video stream, and translates Windows VK
//! keyboard + relative/absolute mouse + scroll wheel events into
//! [`crate::input::Source`] HID reports (including the 100 ms keyboard
//! keepalive required by `input::run`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use leafkvm_common::proto::{self, input_report::Report};
use tokio::sync::{broadcast, watch};
use tokio_enet::{Event, Host, HostConfig, PeerId};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

use crate::input;

use super::{crypto, SessionKeys};

const ENCRYPTION_TAG_LEN: usize = 16;
const MIN_ENCRYPTED_LEN: usize = 4 + ENCRYPTION_TAG_LEN + 4;
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

const MSG_ENCRYPTED: u16 = 0x0001;
const MSG_PING: u16 = 0x0200;
const MSG_LOSS_STATS: u16 = 0x0201;
const MSG_FRAME_STATS: u16 = 0x0204;
const MSG_INPUT_DATA: u16 = 0x0206;
const MSG_INVALIDATE_REF_FRAMES: u16 = 0x0301;
const MSG_REQUEST_IDR_FRAME: u16 = 0x0302;
const MSG_START_B: u16 = 0x0307;

const INPUT_KEY_DOWN: u32 = 0x0000_0003;
const INPUT_KEY_UP: u32 = 0x0000_0004;
const INPUT_MOUSE_MOVE_ABS: u32 = 0x0000_0005;
const INPUT_MOUSE_MOVE_REL: u32 = 0x0000_0007;
const INPUT_MOUSE_BTN_DOWN: u32 = 0x0000_0008;
const INPUT_MOUSE_BTN_UP: u32 = 0x0000_0009;
const INPUT_MOUSE_SCROLL_V: u32 = 0x0000_000A;
const INPUT_MOUSE_SCROLL_H: u32 = 0x5500_0001;

struct HidBridge {
    source: input::Source,
    modifier: u8,
    keys: Vec<u8>,
    buttons: u8,
    abs_x: i32,
    abs_y: i32,
    use_abs: bool,
}

impl HidBridge {
    fn new() -> Self {
        Self {
            source: input::Source::new(),
            modifier: 0,
            keys: Vec::with_capacity(6),
            buttons: 0,
            abs_x: 0,
            abs_y: 0,
            use_abs: false,
        }
    }

    fn has_held_keys(&self) -> bool {
        self.modifier != 0 || !self.keys.is_empty()
    }

    fn send_keyboard(&self) {
        let mut keys = [0u8; 6];
        for (i, &k) in self.keys.iter().take(6).enumerate() {
            keys[i] = k;
        }
        self.source.submit(proto::InputReport {
            report: Some(Report::Keyboard(proto::KeyboardReport {
                modifier: self.modifier as u32,
                keys: keys.to_vec(),
            })),
        });
    }

    fn handle_key(&mut self, vk: u8, down: bool) {
        if let Some(mod_bit) = vk_to_hid_modifier(vk) {
            if down {
                self.modifier |= mod_bit;
            } else {
                self.modifier &= !mod_bit;
            }
            self.send_keyboard();
            return;
        }
        let Some(usage) = vk_to_hid_usage(vk) else {
            trace!("moonlight: unmapped VK 0x{vk:02X}");
            return;
        };
        if down {
            if !self.keys.contains(&usage) && self.keys.len() < 6 {
                self.keys.push(usage);
            }
        } else {
            self.keys.retain(|&k| k != usage);
        }
        self.send_keyboard();
    }

    fn handle_mouse_rel(&mut self, dx: i16, dy: i16) {
        self.use_abs = false;
        self.source.submit(proto::InputReport {
            report: Some(Report::RelMouse(proto::RelMouseReport {
                dx: dx as i32,
                dy: dy as i32,
                buttons: self.buttons as u32,
            })),
        });
    }

    fn handle_mouse_abs(&mut self, x: i16, y: i16, w: i16, h: i16) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.use_abs = true;
        self.abs_x = ((x as i64 * 32767) / w as i64).clamp(0, 32767) as i32;
        self.abs_y = ((y as i64 * 32767) / h as i64).clamp(0, 32767) as i32;
        self.source.submit(proto::InputReport {
            report: Some(Report::AbsMouse(proto::AbsMouseReport {
                x: self.abs_x,
                y: self.abs_y,
                buttons: self.buttons as u32,
            })),
        });
    }

    fn handle_mouse_button(&mut self, ml_btn: u8, down: bool) {
        // Moonlight: 1=Left, 2=Middle, 3=Right, 4=Side/Back, 5=Extra/Forward
        // USB HID:   bit0=Left, bit1=Right, bit2=Middle, bit3=Side, bit4=Extra
        let bit = match ml_btn {
            1 => 0x01,
            3 => 0x02,
            2 => 0x04,
            4 => 0x08,
            5 => 0x10,
            _ => return,
        };
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        if self.use_abs {
            self.source.submit(proto::InputReport {
                report: Some(Report::AbsMouse(proto::AbsMouseReport {
                    x: self.abs_x,
                    y: self.abs_y,
                    buttons: self.buttons as u32,
                })),
            });
        } else {
            self.source.submit(proto::InputReport {
                report: Some(Report::RelMouse(proto::RelMouseReport {
                    dx: 0,
                    dy: 0,
                    buttons: self.buttons as u32,
                })),
            });
        }
    }

    fn handle_scroll(&self, wheel_y: f64, wheel_x: f64) {
        self.source.submit(proto::InputReport {
            report: Some(Report::Wheel(proto::WheelReport {
                wheel_y,
                wheel_x,
                high_precision: true,
                relative: false,
            })),
        });
    }

    fn handle_input_payload(&mut self, data: &[u8]) {
        if data.len() < 4 {
            return;
        }
        let event_type = u32::from_le_bytes(data[0..4].try_into().unwrap());
        let body = &data[4..];
        match event_type {
            INPUT_KEY_DOWN | INPUT_KEY_UP => {
                if body.len() >= 6 {
                    let wire_kc = u16::from_le_bytes(body[1..3].try_into().unwrap());
                    let vk = (wire_kc & 0x00FF) as u8;
                    if vk != 0x00 && vk != 0xFF {
                        self.handle_key(vk, event_type == INPUT_KEY_DOWN);
                    }
                }
            }
            INPUT_MOUSE_MOVE_REL => {
                if body.len() >= 4 {
                    let dx = i16::from_be_bytes(body[0..2].try_into().unwrap());
                    let dy = i16::from_be_bytes(body[2..4].try_into().unwrap());
                    self.handle_mouse_rel(dx, dy);
                }
            }
            INPUT_MOUSE_MOVE_ABS => {
                if body.len() >= 10 {
                    let x = i16::from_be_bytes(body[0..2].try_into().unwrap());
                    let y = i16::from_be_bytes(body[2..4].try_into().unwrap());
                    let w = i16::from_be_bytes(body[6..8].try_into().unwrap());
                    let h = i16::from_be_bytes(body[8..10].try_into().unwrap());
                    self.handle_mouse_abs(x, y, w, h);
                }
            }
            INPUT_MOUSE_BTN_DOWN | INPUT_MOUSE_BTN_UP => {
                if !body.is_empty() {
                    self.handle_mouse_button(body[0], event_type == INPUT_MOUSE_BTN_DOWN);
                }
            }
            INPUT_MOUSE_SCROLL_V => {
                if body.len() >= 2 {
                    let amt = i16::from_be_bytes(body[0..2].try_into().unwrap());
                    self.handle_scroll(amt as f64 / 120.0, 0.0);
                }
            }
            INPUT_MOUSE_SCROLL_H => {
                if body.len() >= 2 {
                    let amt = i16::from_be_bytes(body[0..2].try_into().unwrap());
                    self.handle_scroll(0.0, amt as f64 / 120.0);
                }
            }
            other => {
                trace!("moonlight: ignoring input event 0x{other:08X}");
            }
        }
    }
}

pub(crate) async fn run_control_stream(
    port: u16,
    keys_rx: watch::Receiver<SessionKeys>,
    idr_tx: broadcast::Sender<()>,
    stop: CancellationToken,
) {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    let mut host = match Host::new(HostConfig {
        address: Some(addr),
        peer_count: 16,
        channel_limit: 0x30,
        ..Default::default()
    }) {
        Ok(h) => h,
        Err(e) => {
            warn!("moonlight: failed to bind ENet control host on {addr}: {e}");
            return;
        }
    };

    info!("moonlight: ENet control channel listening on UDP :{port}");

    let mut hid = HidBridge::new();
    let mut connected_peer: Option<PeerId> = None;
    let mut last_activity = Instant::now();
    let mut last_keepalive = Instant::now();

    while !stop.is_cancelled() {
        if connected_peer.is_some() && last_activity.elapsed() > STREAM_IDLE_TIMEOUT {
            info!("moonlight: control stream idle timeout, closing");
            break;
        }

        if hid.has_held_keys() && last_keepalive.elapsed() >= Duration::from_millis(100) {
            hid.send_keyboard();
            last_keepalive = Instant::now();
        }

        let event = tokio::select! {
            _ = stop.cancelled() => break,
            ev = host.service(Duration::from_millis(10)) => ev,
        };

        match event {
            Ok(Some(Event::Connect { peer_id, .. })) => {
                info!("moonlight: ENet control peer connected ({peer_id:?})");
                connected_peer = Some(peer_id);
                last_activity = Instant::now();
                let _ = idr_tx.send(());
            }
            Ok(Some(Event::Disconnect { peer_id, .. })) => {
                info!("moonlight: ENet control peer disconnected ({peer_id:?})");
                if connected_peer == Some(peer_id) {
                    if hid.has_held_keys() {
                        hid.modifier = 0;
                        hid.keys.clear();
                        hid.send_keyboard();
                    }
                    stop.cancel();
                    break;
                }
            }
            Ok(Some(Event::Receive { packet, .. })) => {
                last_activity = Instant::now();
                handle_control_packet(packet.data(), &keys_rx, &idr_tx, &mut hid);
            }
            Ok(None) => {}
            Err(e) => {
                warn!("moonlight: ENet service error: {e}");
                break;
            }
        }
    }

    info!("moonlight: ENet control channel stopped");
}

fn handle_control_packet(
    raw: &[u8],
    keys_rx: &watch::Receiver<SessionKeys>,
    idr_tx: &broadcast::Sender<()>,
    hid: &mut HidBridge,
) {
    if raw.len() < 4 {
        return;
    }
    let msg_type = u16::from_le_bytes(raw[0..2].try_into().unwrap());
    let decrypted_buf;
    let buf = if msg_type == MSG_ENCRYPTED {
        if raw.len() < MIN_ENCRYPTED_LEN {
            return;
        }
        let seq = u32::from_le_bytes(raw[4..8].try_into().unwrap());
        let tag: [u8; 16] = raw[8..8 + ENCRYPTION_TAG_LEN].try_into().unwrap();
        let payload = &raw[8 + ENCRYPTION_TAG_LEN..];

        let mut iv = [0u8; 12];
        iv[0..4].copy_from_slice(&seq.to_le_bytes());
        iv[10] = b'C';
        iv[11] = b'C';

        let keys = keys_rx.borrow();
        let Ok(key) = <[u8; 16]>::try_from(keys.remote_input_key.as_slice()) else {
            return;
        };
        match crypto::aes_gcm_decrypt_detached(&key, &iv, &tag, payload) {
            Ok(plain) => {
                decrypted_buf = plain;
                decrypted_buf.as_slice()
            }
            Err(e) => {
                warn!("moonlight: failed to decrypt control message: {e}");
                return;
            }
        }
    } else {
        raw
    };

    if buf.len() < 4 {
        return;
    }
    let inner_type = u16::from_le_bytes(buf[0..2].try_into().unwrap());
    match inner_type {
        MSG_PING => trace!("moonlight: control PING"),
        MSG_START_B => {
            debug!("moonlight: control START_B received");
            let _ = idr_tx.send(());
        }
        MSG_REQUEST_IDR_FRAME | MSG_INVALIDATE_REF_FRAMES => {
            debug!("moonlight: control IDR request (0x{inner_type:04X})");
            let _ = idr_tx.send(());
        }
        MSG_INPUT_DATA => {
            if buf.len() >= 8 {
                let len = u32::from_be_bytes(buf[4..8].try_into().unwrap()) as usize;
                if buf.len() >= 8 + len {
                    hid.handle_input_payload(&buf[8..8 + len]);
                }
            }
        }
        MSG_LOSS_STATS | MSG_FRAME_STATS => {}
        other => trace!("moonlight: control msg 0x{other:04X} (len={})", buf.len()),
    }
}

/// Windows Virtual-Key -> USB HID Keyboard Modifier bitmask.
fn vk_to_hid_modifier(vk: u8) -> Option<u8> {
    match vk {
        0x11 | 0xA2 => Some(0x01), // VK_CONTROL / VK_LCONTROL -> Left Ctrl
        0x10 | 0xA0 => Some(0x02), // VK_SHIFT   / VK_LSHIFT   -> Left Shift
        0x12 | 0xA4 => Some(0x04), // VK_MENU    / VK_LMENU    -> Left Alt
        0x5B => Some(0x08),        // VK_LWIN                  -> Left Meta
        0xA3 => Some(0x10),        // VK_RCONTROL              -> Right Ctrl
        0xA1 => Some(0x20),        // VK_RSHIFT                -> Right Shift
        0xA5 => Some(0x40),        // VK_RMENU                 -> Right Alt
        0x5C => Some(0x80),        // VK_RWIN                  -> Right Meta
        _ => None,
    }
}

/// Windows Virtual-Key -> USB HID Keyboard Usage ID (Usage Page 0x07).
fn vk_to_hid_usage(vk: u8) -> Option<u8> {
    let usage = match vk {
        0x41..=0x5A => 0x04 + (vk - 0x41), // A..Z
        0x31..=0x39 => 0x1E + (vk - 0x31), // 1..9
        0x30 => 0x27,                      // 0
        0x0D => 0x28,                      // Enter
        0x1B => 0x29,                      // Escape
        0x08 => 0x2A,                      // Backspace
        0x09 => 0x2B,                      // Tab
        0x20 => 0x2C,                      // Space
        0xBD => 0x2D,                      // - _
        0xBB => 0x2E,                      // = +
        0xDB => 0x2F,                      // [ {
        0xDD => 0x30,                      // ] }
        0xDC => 0x31,                      // \ |
        0xBA => 0x33,                      // ; :
        0xDE => 0x34,                      // ' "
        0xC0 => 0x35,                      // ` ~
        0xBC => 0x36,                      // , <
        0xBE => 0x37,                      // . >
        0xBF => 0x38,                      // / ?
        0x14 => 0x39,                      // CapsLock
        0x70..=0x7B => 0x3A + (vk - 0x70), // F1..F12
        0x2C => 0x46,                      // PrintScreen
        0x91 => 0x47,                      // ScrollLock
        0x13 => 0x48,                      // Pause
        0x2D => 0x49,                      // Insert
        0x24 => 0x4A,                      // Home
        0x21 => 0x4B,                      // PageUp
        0x2E => 0x4C,                      // Delete
        0x23 => 0x4D,                      // End
        0x22 => 0x4E,                      // PageDown
        0x27 => 0x4F,                      // RightArrow
        0x25 => 0x50,                      // LeftArrow
        0x28 => 0x51,                      // DownArrow
        0x26 => 0x52,                      // UpArrow
        0x90 => 0x53,                      // NumLock
        0x6F => 0x54,                      // KP /
        0x6A => 0x55,                      // KP *
        0x6D => 0x56,                      // KP -
        0x6B => 0x57,                      // KP +
        0x61..=0x69 => 0x59 + (vk - 0x61), // KP 1..9
        0x60 => 0x62,                      // KP 0
        0x6E => 0x63,                      // KP .
        0xE2 => 0x64,                      // Non-US \ |
        0x5D => 0x65,                      // Application / Menu
        0x7C..=0x87 => 0x68 + (vk - 0x7C), // F13..F24
        _ => return None,
    };
    Some(usage)
}
