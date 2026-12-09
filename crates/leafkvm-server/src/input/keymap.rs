// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Key names to USB HID usage codes.
//!
//! Names are the frontend's vocabulary (`KeyA`, `ShiftLeft`, ... — mostly DOM
//! `KeyboardEvent.code` values); the guest wants HID usage codes. The table is
//! also used to populate the macro sandbox's `Key` constants.
//!
//! Sorted by name; looked up with a binary search.

/// Key name -> HID usage code (Keyboard/Keypad usage page).
pub(super) static KEYS: &[(&str, u8)] = &[
    ("Again", 0x79),
    ("AltGr", 0xe6),
    ("AltLeft", 0xe2),
    ("AltRight", 0xe6),
    ("AlternateErase", 0x9d),
    ("Application", 0x65),
    ("ArrowDown", 0x51),
    ("ArrowLeft", 0x50),
    ("ArrowRight", 0x4f),
    ("ArrowUp", 0x52),
    ("Attention", 0x9a),
    ("Backquote", 0x35),
    ("Backslash", 0x31),
    ("Backspace", 0x2a),
    ("BracketLeft", 0x2f),
    ("BracketRight", 0x30),
    ("Cancel", 0x9b),
    ("CapsLock", 0x39),
    ("Clear", 0x9c),
    ("ClearAgain", 0xa2),
    ("Comma", 0x36),
    ("Compose", 0xe3),
    ("ContextMenu", 0x65),
    ("ControlLeft", 0xe0),
    ("ControlRight", 0xe4),
    ("Copy", 0x7c),
    ("CrSel", 0xa3),
    ("CurrencySubunit", 0xb5),
    ("CurrencyUnit", 0xb4),
    ("Cut", 0x7b),
    ("DecimalSeparator", 0xb3),
    ("Delete", 0x4c),
    ("Digit0", 0x27),
    ("Digit1", 0x1e),
    ("Digit2", 0x1f),
    ("Digit3", 0x20),
    ("Digit4", 0x21),
    ("Digit5", 0x22),
    ("Digit6", 0x23),
    ("Digit7", 0x24),
    ("Digit8", 0x25),
    ("Digit9", 0x26),
    ("End", 0x4d),
    ("Enter", 0x28),
    ("Equal", 0x2e),
    ("Escape", 0x29),
    ("ExSel", 0xa4),
    ("Execute", 0x74),
    ("F1", 0x3a),
    ("F10", 0x43),
    ("F11", 0x44),
    ("F12", 0x45),
    ("F13", 0x68),
    ("F14", 0x69),
    ("F15", 0x6a),
    ("F16", 0x6b),
    ("F17", 0x6c),
    ("F18", 0x6d),
    ("F19", 0x6e),
    ("F2", 0x3b),
    ("F20", 0x6f),
    ("F21", 0x70),
    ("F22", 0x71),
    ("F23", 0x72),
    ("F24", 0x73),
    ("F3", 0x3c),
    ("F4", 0x3d),
    ("F5", 0x3e),
    ("F6", 0x3f),
    ("F7", 0x40),
    ("F8", 0x41),
    ("F9", 0x42),
    ("Find", 0x7e),
    ("Grave", 0x35),
    ("Hangeul", 0x90),
    ("Hanja", 0x91),
    ("HashTilde", 0x32),
    ("Help", 0x75),
    ("Henkan", 0x8a),
    ("Hiragana", 0x93),
    ("Home", 0x4a),
    ("Insert", 0x49),
    ("International7", 0x8d),
    ("International8", 0x8e),
    ("International9", 0x8f),
    ("IntlBackslash", 0x64),
    ("KPJPComma", 0x8c),
    ("Katakana", 0x92),
    ("KatakanaHiragana", 0x88),
    ("KeyA", 0x04),
    ("KeyB", 0x05),
    ("KeyC", 0x06),
    ("KeyD", 0x07),
    ("KeyE", 0x08),
    ("KeyF", 0x09),
    ("KeyG", 0x0a),
    ("KeyH", 0x0b),
    ("KeyI", 0x0c),
    ("KeyJ", 0x0d),
    ("KeyK", 0x0e),
    ("KeyL", 0x0f),
    ("KeyM", 0x10),
    ("KeyN", 0x11),
    ("KeyO", 0x12),
    ("KeyP", 0x13),
    ("KeyQ", 0x14),
    ("KeyR", 0x15),
    ("KeyRO", 0x87),
    ("KeyS", 0x16),
    ("KeyT", 0x17),
    ("KeyU", 0x18),
    ("KeyV", 0x19),
    ("KeyW", 0x1a),
    ("KeyX", 0x1b),
    ("KeyY", 0x1c),
    ("KeyZ", 0x1d),
    ("Lang6", 0x95),
    ("Lang7", 0x96),
    ("Lang8", 0x97),
    ("Lang9", 0x98),
    ("LockingCapsLock", 0x82),
    ("LockingNumLock", 0x83),
    ("LockingScrollLock", 0x84),
    ("Menu", 0x76),
    ("MetaLeft", 0xe3),
    ("MetaRight", 0xe7),
    ("Minus", 0x2d),
    ("Muhenkan", 0x8b),
    ("Mute", 0x7f),
    ("NumLock", 0x53),
    ("Numpad0", 0x62),
    ("Numpad00", 0xb0),
    ("Numpad000", 0xb1),
    ("Numpad1", 0x59),
    ("Numpad2", 0x5a),
    ("Numpad3", 0x5b),
    ("Numpad4", 0x5c),
    ("Numpad5", 0x5d),
    ("Numpad6", 0x5e),
    ("Numpad7", 0x5f),
    ("Numpad8", 0x60),
    ("Numpad9", 0x61),
    ("NumpadAdd", 0x57),
    ("NumpadAnd", 0xc7),
    ("NumpadAt", 0xce),
    ("NumpadBackspace", 0xbb),
    ("NumpadBinary", 0xda),
    ("NumpadCircumflex", 0xc3),
    ("NumpadClear", 0xd8),
    ("NumpadClearEntry", 0xd9),
    ("NumpadColon", 0xcb),
    ("NumpadComma", 0x85),
    ("NumpadDecimal", 0x63),
    ("NumpadDecimalBase", 0xdc),
    ("NumpadDelete", 0x63),
    ("NumpadDivide", 0x54),
    ("NumpadDownArrow", 0x5a),
    ("NumpadEnd", 0x59),
    ("NumpadEnter", 0x58),
    ("NumpadEqual", 0x67),
    ("NumpadExclamation", 0xcf),
    ("NumpadGreaterThan", 0xc6),
    ("NumpadHexadecimal", 0xdd),
    ("NumpadHome", 0x5f),
    ("NumpadKeyA", 0xbc),
    ("NumpadKeyB", 0xbd),
    ("NumpadKeyC", 0xbe),
    ("NumpadKeyD", 0xbf),
    ("NumpadKeyE", 0xc0),
    ("NumpadKeyF", 0xc1),
    ("NumpadLeftArrow", 0x5c),
    ("NumpadLeftBrace", 0xb8),
    ("NumpadLeftParen", 0xb6),
    ("NumpadLessThan", 0xc5),
    ("NumpadLogicalAnd", 0xc8),
    ("NumpadLogicalOr", 0xca),
    ("NumpadMemoryAdd", 0xd3),
    ("NumpadMemoryClear", 0xd2),
    ("NumpadMemoryDivide", 0xd6),
    ("NumpadMemoryMultiply", 0xd5),
    ("NumpadMemoryRecall", 0xd1),
    ("NumpadMemoryStore", 0xd0),
    ("NumpadMemorySubtract", 0xd4),
    ("NumpadMultiply", 0x55),
    ("NumpadOctal", 0xdb),
    ("NumpadOctathorpe", 0xcc),
    ("NumpadOr", 0xc9),
    ("NumpadPageDown", 0x5b),
    ("NumpadPageUp", 0x61),
    ("NumpadPercent", 0xc4),
    ("NumpadPlusMinus", 0xd7),
    ("NumpadRightArrow", 0x5e),
    ("NumpadRightBrace", 0xb9),
    ("NumpadRightParen", 0xb7),
    ("NumpadSpace", 0xcd),
    ("NumpadSubtract", 0x56),
    ("NumpadTab", 0xba),
    ("NumpadUpArrow", 0x60),
    ("NumpadXOR", 0xc2),
    ("Octothorpe", 0x32),
    ("Operation", 0xa1),
    ("Out", 0xa0),
    ("PageDown", 0x4e),
    ("PageUp", 0x4b),
    ("Paste", 0x7d),
    ("Pause", 0x48),
    ("Period", 0x37),
    ("Power", 0x66),
    ("PrintScreen", 0x46),
    ("Prior", 0x9d),
    ("Quote", 0x34),
    ("Return", 0x9e),
    ("ScrollLock", 0x47),
    ("Select", 0x77),
    ("Semicolon", 0x33),
    ("Separator", 0x9f),
    ("ShiftLeft", 0xe1),
    ("ShiftRight", 0xe5),
    ("Slash", 0x38),
    ("Space", 0x2c),
    ("Stop", 0x78),
    ("SystemRequest", 0x9a),
    ("Tab", 0x2b),
    ("ThousandsSeparator", 0xb2),
    ("Tilde", 0x35),
    ("Undo", 0x7a),
    ("VolumeDown", 0x81),
    ("VolumeUp", 0x80),
    ("Yen", 0x89),
    ("ZenkakuHankaku", 0x94),
];

/// HID usage for a key name, exactly as spelled in [`KEYS`]. For
/// compile-time tables: a name [`KEYS`] lacks fails the build (in a
/// `static` or `const` initializer) or panics.
pub(super) const fn usage_const(name: &str) -> u8 {
    let mut i = 0;
    while i < KEYS.len() {
        let (key, usage) = KEYS[i];
        if key.len() == name.len() {
            let (a, b) = (key.as_bytes(), name.as_bytes());
            let mut j = 0;
            while j < a.len() && a[j] == b[j] {
                j += 1;
            }
            if j == a.len() {
                return usage;
            }
        }
        i += 1;
    }
    panic!("unknown key name")
}

/// Like [`usage`], ignoring ASCII case ("enter", "f5", "keyz").
pub(super) fn usage_ignore_case(name: &str) -> Option<u8> {
    KEYS.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|&(_, usage)| usage)
}

#[cfg(test)]
mod tests {
    #[test]
    fn tables_are_sorted_for_binary_search() {
        assert!(super::KEYS.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn names_resolve_exactly_or_ignoring_case() {
        assert_eq!(super::usage_const("ZenkakuHankaku"), 0x94);
        assert_eq!(super::usage_ignore_case("keya"), Some(0x04));
        assert_eq!(super::usage_ignore_case("PAGEDOWN"), Some(0x4e));
        assert_eq!(super::usage_ignore_case("Prt Sc"), None);
        const KEY_A: u8 = super::usage_const("KeyA");
        assert_eq!(KEY_A, 0x04);
        assert_eq!(super::usage_const("IntlBackslash"), 0x64);
    }
}
