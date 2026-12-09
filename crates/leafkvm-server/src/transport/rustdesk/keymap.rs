//! Linux evdev `KEY_*` -> USB HID Usage / Modifier mapping and held-key
//! bookkeeping for the RustDesk external input backend.

use leafkvm_common::proto;

/// Standard USB HID modifier bitmask (byte 0 of boot keyboard report).
const MOD_LCTRL: u8 = 0x01;
const MOD_LSHIFT: u8 = 0x02;
const MOD_LALT: u8 = 0x04;
const MOD_LMETA: u8 = 0x08;
const MOD_RCTRL: u8 = 0x10;
const MOD_RSHIFT: u8 = 0x20;
const MOD_RALT: u8 = 0x40;
const MOD_RMETA: u8 = 0x80;

pub enum HidKey {
    Modifier(u8),
    Usage(u8),
}

/// Map standard Linux `input-event-codes.h` evdev `KEY_*` to USB HID.
pub fn evdev_to_hid(code: u32) -> Option<HidKey> {
    use HidKey::{Modifier, Usage};
    Some(match code {
        // Modifiers
        29 => Modifier(MOD_LCTRL),
        42 => Modifier(MOD_LSHIFT),
        56 => Modifier(MOD_LALT),
        125 => Modifier(MOD_LMETA),
        97 => Modifier(MOD_RCTRL),
        54 => Modifier(MOD_RSHIFT),
        100 => Modifier(MOD_RALT),
        126 => Modifier(MOD_RMETA),

        // Letters (USB HID A=0x04..Z=0x1D)
        30 => Usage(0x04), // A
        48 => Usage(0x05), // B
        46 => Usage(0x06), // C
        32 => Usage(0x07), // D
        18 => Usage(0x08), // E
        33 => Usage(0x09), // F
        34 => Usage(0x0A), // G
        35 => Usage(0x0B), // H
        23 => Usage(0x0C), // I
        36 => Usage(0x0D), // J
        37 => Usage(0x0E), // K
        38 => Usage(0x0F), // L
        50 => Usage(0x10), // M
        49 => Usage(0x11), // N
        24 => Usage(0x12), // O
        25 => Usage(0x13), // P
        16 => Usage(0x14), // Q
        19 => Usage(0x15), // R
        31 => Usage(0x16), // S
        20 => Usage(0x17), // T
        22 => Usage(0x18), // U
        47 => Usage(0x19), // V
        17 => Usage(0x1A), // W
        45 => Usage(0x1B), // X
        21 => Usage(0x1C), // Y
        44 => Usage(0x1D), // Z

        // Number row
        2 => Usage(0x1E),  // 1
        3 => Usage(0x1F),  // 2
        4 => Usage(0x20),  // 3
        5 => Usage(0x21),  // 4
        6 => Usage(0x22),  // 5
        7 => Usage(0x23),  // 6
        8 => Usage(0x24),  // 7
        9 => Usage(0x25),  // 8
        10 => Usage(0x26), // 9
        11 => Usage(0x27), // 0

        // Control & punctuation
        28 => Usage(0x28), // Enter
        1 => Usage(0x29),  // Escape
        14 => Usage(0x2A), // Backspace
        15 => Usage(0x2B), // Tab
        57 => Usage(0x2C), // Space
        12 => Usage(0x2D), // -
        13 => Usage(0x2E), // =
        26 => Usage(0x2F), // [
        27 => Usage(0x30), // ]
        43 => Usage(0x31), // \
        39 => Usage(0x33), // ;
        40 => Usage(0x34), // '
        41 => Usage(0x35), // `
        51 => Usage(0x36), // ,
        52 => Usage(0x37), // .
        53 => Usage(0x38), // /
        58 => Usage(0x39), // CapsLock

        // Function keys F1..F12
        59 => Usage(0x3A),
        60 => Usage(0x3B),
        61 => Usage(0x3C),
        62 => Usage(0x3D),
        63 => Usage(0x3E),
        64 => Usage(0x3F),
        65 => Usage(0x40),
        66 => Usage(0x41),
        67 => Usage(0x42),
        68 => Usage(0x43),
        87 => Usage(0x44),
        88 => Usage(0x45),

        // Navigation & system
        99 => Usage(0x46),  // PrintScreen / SysRq
        70 => Usage(0x47),  // ScrollLock
        119 => Usage(0x48), // Pause
        110 => Usage(0x49), // Insert
        102 => Usage(0x4A), // Home
        104 => Usage(0x4B), // PageUp
        111 => Usage(0x4C), // Delete
        107 => Usage(0x4D), // End
        109 => Usage(0x4E), // PageDown
        106 => Usage(0x4F), // Right
        105 => Usage(0x50), // Left
        108 => Usage(0x51), // Down
        103 => Usage(0x52), // Up

        // Numpad
        69 => Usage(0x53), // NumLock
        98 => Usage(0x54), // KP /
        55 => Usage(0x55), // KP *
        74 => Usage(0x56), // KP -
        78 => Usage(0x57), // KP +
        96 => Usage(0x58), // KP Enter
        79 => Usage(0x59), // KP 1
        80 => Usage(0x5A), // KP 2
        81 => Usage(0x5B), // KP 3
        75 => Usage(0x5C), // KP 4
        76 => Usage(0x5D), // KP 5
        77 => Usage(0x5E), // KP 6
        71 => Usage(0x5F), // KP 7
        72 => Usage(0x60), // KP 8
        73 => Usage(0x61), // KP 9
        82 => Usage(0x62), // KP 0
        83 => Usage(0x63), // KP .

        86 => Usage(0x64),  // Non-US \ |
        127 => Usage(0x65), // Application / Menu

        // Media keys (keyboard page fallback)
        113 => Usage(0x7F), // Mute
        115 => Usage(0x80), // VolumeUp
        114 => Usage(0x81), // VolumeDown

        _ => return None,
    })
}

/// Whole-state 6-key-rollover keyboard tracker for translating edge-triggered
/// RustDesk `KeyEvent`s into `leafkvm-server`'s whole-state `KeyboardReport`
/// (with 100 ms keepalive).
#[derive(Default, Clone, Debug)]
pub struct HeldKeys {
    modifier: u8,
    keys: [u8; 6],
}

impl HeldKeys {
    pub fn is_empty(&self) -> bool {
        self.modifier == 0 && self.keys == [0; 6]
    }

    pub fn clear(&mut self) {
        self.modifier = 0;
        self.keys = [0; 6];
    }

    pub fn update(&mut self, evdev_code: u32, down: bool) -> bool {
        let Some(hid) = evdev_to_hid(evdev_code) else {
            return false;
        };
        match hid {
            HidKey::Modifier(bit) => {
                if down {
                    self.modifier |= bit;
                } else {
                    self.modifier &= !bit;
                }
            }
            HidKey::Usage(u) => {
                if down {
                    if !self.keys.contains(&u) {
                        if let Some(slot) = self.keys.iter_mut().find(|k| **k == 0) {
                            *slot = u;
                        }
                    }
                } else {
                    for slot in &mut self.keys {
                        if *slot == u {
                            *slot = 0;
                        }
                    }
                }
            }
        }
        true
    }

    pub fn to_report(&self) -> proto::InputReport {
        proto::InputReport {
            report: Some(proto::input_report::Report::Keyboard(
                proto::KeyboardReport {
                    modifier: self.modifier as u32,
                    keys: self.keys.to_vec(),
                },
            )),
        }
    }
}
