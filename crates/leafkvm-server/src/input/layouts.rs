// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Guest keyboard layouts: which key taps type each character.
//!
//! The guest only ever receives key positions and turns them into
//! characters with its own OS layout, so typing text needs that layout
//! (the `keyboard_layout` device property). The same layout differs
//! between OSes (AltGr layer, dead keys), so each comes three times:
//! `de-DE-win`, `de-DE-linux`, `de-DE-mac`; a bare `de-DE` means Windows.
//! The tables in `layouts/data.rs` are generated (see that file's header):
//! a character is one key with Shift and/or the OS's Alt (AltGr, Option),
//! or a dead key followed by a key or Space. Key names are resolved
//! against [`keymap`] at compile time, so a misspelt one fails the build.
//!
//! The web UI gets the same tables as JSON ([`Layout::json`], served over
//! HTTP) to warn about characters a paste cannot type.

use std::sync::OnceLock;

use serde_json::{Map, Value};

use super::keymap;

const SHIFT_LEFT: u8 = 0xe1;
const ALT_LEFT: u8 = 0xe2;
const ALT_RIGHT: u8 = 0xe6;

/// Layout id suffixes, by guest OS; a bare id means the first.
const PLATFORMS: [&str; 3] = ["win", "linux", "mac"];

/// One key tap with the modifiers held for it. Tables hold thousands of
/// these, so they are two bytes and no pointers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tap {
    pub(super) key: u8,
    modifiers: u8,
}

/// [`Tap`] modifier bits: left Shift; the Alt key, right Alt as AltGr
/// (Windows, Linux) or left Alt as Option (macOS, where some layouts take
/// right Option + left Shift for Shift alone).
const SHIFT: u8 = 1;
const ALT_GR: u8 = 2;
const OPTION: u8 = 4;

impl Tap {
    const NONE: Tap = Tap {
        key: 0,
        modifiers: 0,
    };

    const fn new(name: &str, modifiers: u8) -> Self {
        Self {
            key: keymap::usage_const(name),
            modifiers,
        }
    }

    pub(super) fn shift(&self) -> bool {
        self.modifiers & SHIFT != 0
    }

    /// The Alt key's usage, if one is held.
    pub(super) fn alt(&self) -> Option<u8> {
        if self.modifiers & ALT_GR != 0 {
            Some(ALT_RIGHT)
        } else if self.modifiers & OPTION != 0 {
            Some(ALT_LEFT)
        } else {
            None
        }
    }

    /// Usages to hold together: Shift, Alt, then the key.
    pub(super) fn usages(&self) -> Vec<u8> {
        let shift = self.shift().then_some(SHIFT_LEFT);
        [shift, self.alt(), Some(self.key)]
            .into_iter()
            .flatten()
            .collect()
    }

    /// The key's `KeyboardEvent.code` name.
    fn name(&self) -> &'static str {
        TABLE_KEYS
            .iter()
            .copied()
            .find(|&name| keymap::usage_const(name) == self.key)
            .unwrap_or("")
    }
}

/// The keys the tables use, for naming them in JSON.
const TABLE_KEYS: &[&str] = &[
    "Backquote",
    "Digit1",
    "Digit2",
    "Digit3",
    "Digit4",
    "Digit5",
    "Digit6",
    "Digit7",
    "Digit8",
    "Digit9",
    "Digit0",
    "Minus",
    "Equal",
    "KeyQ",
    "KeyW",
    "KeyE",
    "KeyR",
    "KeyT",
    "KeyY",
    "KeyU",
    "KeyI",
    "KeyO",
    "KeyP",
    "BracketLeft",
    "BracketRight",
    "Backslash",
    "KeyA",
    "KeyS",
    "KeyD",
    "KeyF",
    "KeyG",
    "KeyH",
    "KeyJ",
    "KeyK",
    "KeyL",
    "Semicolon",
    "Quote",
    "IntlBackslash",
    "KeyZ",
    "KeyX",
    "KeyC",
    "KeyV",
    "KeyB",
    "KeyN",
    "KeyM",
    "Comma",
    "Period",
    "Slash",
    "Space",
    "Enter",
];

/// The taps that type one character, in order: one key, or a dead key and
/// then the key (or Space) it combines with.
pub(super) type Combo = [Tap];

/// One table row: a character and its one or two taps.
#[derive(Clone, Copy)]
struct Entry {
    char: char,
    taps: [Tap; 2],
    len: u8,
}

impl Entry {
    fn combo(&'static self) -> &'static Combo {
        &self.taps[..usize::from(self.len)]
    }
}

pub(super) struct Layout {
    /// The `keyboard_layout` value, with its OS suffix.
    pub(super) id: &'static str,
    /// The OS's name for the layout.
    pub(super) name: &'static str,
    /// Where the table was generated from.
    source: &'static str,
    /// Sorted by character.
    chars: &'static [Entry],
    json: OnceLock<String>,
}

impl Layout {
    pub(super) fn get(&self, char: char) -> Option<&'static Combo> {
        let index = self
            .chars
            .binary_search_by_key(&char, |entry| entry.char)
            .ok()?;
        Some(self.chars[index].combo())
    }

    #[cfg(test)]
    pub(super) fn chars(&self) -> impl Iterator<Item = (char, &'static Combo)> {
        self.chars.iter().map(|entry| (entry.char, entry.combo()))
    }

    /// The table for the web UI, built on first use: `{"id", "name",
    /// "source", "chars": {"@": [{"key": "KeyQ", "altRight": true}], ...}}`
    /// (`altLeft` for Option).
    pub(super) fn json(&'static self) -> &'static str {
        self.json.get_or_init(|| {
            let chars: Map<String, Value> = self
                .chars
                .iter()
                .map(|entry| {
                    let taps = entry
                        .combo()
                        .iter()
                        .map(|tap| {
                            let mut json = Map::new();
                            json.insert("key".into(), tap.name().into());
                            if tap.shift() {
                                json.insert("shift".into(), true.into());
                            }
                            match tap.alt() {
                                Some(ALT_RIGHT) => {
                                    json.insert("altRight".into(), true.into());
                                }
                                Some(_) => {
                                    json.insert("altLeft".into(), true.into());
                                }
                                None => {}
                            }
                            Value::Object(json)
                        })
                        .collect();
                    (entry.char.to_string(), Value::Array(taps))
                })
                .collect();
            let mut layout = Map::new();
            layout.insert("id".into(), self.id.into());
            layout.insert("name".into(), self.name.into());
            layout.insert("source".into(), self.source.into());
            layout.insert("chars".into(), Value::Object(chars));
            Value::Object(layout).to_string()
        })
    }
}

/// One tap in a table: `[KeyA]`, `[Shift KeyA]`, `[AltGr KeyQ]`,
/// `[Shift AltGr KeyQ]`, and with `Opt` (left Alt) for macOS.
macro_rules! tap {
    (Shift AltGr $key:ident) => {
        Tap::new(stringify!($key), SHIFT | ALT_GR)
    };
    (AltGr $key:ident) => {
        Tap::new(stringify!($key), ALT_GR)
    };
    (Shift Opt $key:ident) => {
        Tap::new(stringify!($key), SHIFT | OPTION)
    };
    (Opt $key:ident) => {
        Tap::new(stringify!($key), OPTION)
    };
    (Shift $key:ident) => {
        Tap::new(stringify!($key), SHIFT)
    };
    ($key:ident) => {
        Tap::new(stringify!($key), 0)
    };
}

/// One table row: a character and one or two taps.
macro_rules! entry {
    ($char:literal [$($a:tt)+]) => {
        Entry { char: $char, taps: [tap!($($a)+), Tap::NONE], len: 1 }
    };
    ($char:literal [$($a:tt)+] [$($b:tt)+]) => {
        Entry { char: $char, taps: [tap!($($a)+), tap!($($b)+)], len: 2 }
    };
}

/// The tables: per layout, characters (sorted) and the taps typing each.
macro_rules! layouts {
    ($( $name:ident = $id:literal, $title:literal, $source:literal {
        $( $char:literal => $( [ $($tap:tt)+ ] )+ ; )*
    } )*) => {
        $(
            static $name: Layout = Layout {
                id: $id,
                name: $title,
                source: $source,
                chars: &[ $( entry!($char $( [ $($tap)+ ] )+) ),* ],
                json: OnceLock::new(),
            };
        )*
        static LAYOUTS: &[&Layout] = &[ $( &$name ),* ];
    };
}

include!("layouts/data.rs");

/// The layout for a `keyboard_layout` value: `<locale>-<win|linux|mac>`,
/// or a bare locale for Windows. Empty and the legacy "en_US" mean en-US,
/// like the web UI.
pub(super) fn get(id: &str) -> Option<&'static Layout> {
    let id = match id {
        "" | "en_US" => "en-US",
        id => id,
    };
    let find = |id: &str| LAYOUTS.iter().copied().find(|layout| layout.id == id);
    let platform = id.rsplit_once('-').map(|(_, platform)| platform);
    if platform.is_some_and(|platform| PLATFORMS.contains(&platform)) {
        find(id)
    } else {
        find(&format!("{id}-{}", PLATFORMS[0]))
    }
}

/// Every layout id (with its OS suffix).
#[cfg(test)]
pub(super) fn ids() -> impl Iterator<Item = &'static str> {
    LAYOUTS.iter().map(|layout| layout.id)
}

/// The locales, for messages: each takes the `-win`, `-linux` and `-mac`
/// suffixes.
pub(super) fn locales() -> impl Iterator<Item = &'static str> {
    let windows = format!("-{}", PLATFORMS[0]);
    LAYOUTS
        .iter()
        .filter_map(move |layout| layout.id.strip_suffix(windows.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACE: u8 = 0x2c;

    fn taps(layout: &Layout, char: char) -> Vec<Vec<u8>> {
        layout.get(char).unwrap().iter().map(Tap::usages).collect()
    }

    #[test]
    fn tables_are_sorted_and_complete() {
        // Printable ASCII the layout has no key for.
        let no_ascii = |id| match id {
            "it-IT-win" => "`~",
            "et-EE-mac" => "^`",
            _ => "",
        };
        for layout in LAYOUTS {
            assert!(
                layout.chars.windows(2).all(|w| w[0].char < w[1].char),
                "{}: unsorted or duplicate characters",
                layout.id
            );
            for char in (' '..='~').chain(['\n']) {
                assert_eq!(
                    layout.get(char).is_none(),
                    no_ascii(layout.id).contains(char),
                    "{} {char:?}",
                    layout.id
                );
            }
            for (char, combo) in layout.chars() {
                assert!(matches!(combo.len(), 1 | 2), "{}", layout.id);
                for tap in combo {
                    assert!(
                        !tap.name().is_empty(),
                        "{} {char:?}: unnamed key",
                        layout.id
                    );
                }
            }
        }
    }

    #[test]
    fn taps_follow_the_windows_layouts() {
        let de = get("de-DE").unwrap();
        // '@' is AltGr+Q; '<' is the ISO key left of Z.
        assert_eq!(taps(de, '@'), vec![vec![ALT_RIGHT, 0x14]]);
        assert_eq!(taps(de, '<'), vec![vec![0x64]]);
        assert_eq!(taps(de, '|'), vec![vec![ALT_RIGHT, 0x64]]);
        // '^' is a dead key: tap it, then Space; 'â' combines it with A.
        assert_eq!(taps(de, '^'), vec![vec![0x35], vec![SPACE]]);
        assert_eq!(taps(de, 'â'), vec![vec![0x35], vec![0x04]]);
        // Norwegian is QWERTY, Belgian AZERTY.
        assert_eq!(taps(get("nb-NO").unwrap(), 'y'), vec![vec![0x1c]]);
        let be = get("nl-BE").unwrap();
        assert_eq!(taps(be, 'a'), vec![vec![0x14]]);
        assert_eq!(taps(be, 'w'), vec![vec![0x1d]]);
        // Spanish tilde: AltGr+4 dead key, then the letter.
        assert_eq!(
            taps(get("es-ES").unwrap(), 'ã'),
            vec![vec![ALT_RIGHT, 0x21], vec![0x04]]
        );
        // US has no AltGr layer.
        let us = get("en-US").unwrap();
        assert!(us
            .chars()
            .all(|(_, combo)| combo.iter().all(|tap| tap.alt().is_none())));
        assert_eq!(us.chars().count(), 96);
    }

    #[test]
    fn linux_and_mac_have_their_own_tables() {
        // Spanish tilde: AltGr+Ñ on Linux (AltGr+4 on Windows).
        let es = get("es-ES-linux").unwrap();
        assert_eq!(taps(es, 'ã'), vec![vec![ALT_RIGHT, 0x33], vec![0x04]]);
        // German '@' is Option+L on a Mac; Option is the left Alt.
        let de = get("de-DE-mac").unwrap();
        assert_eq!(taps(de, '@'), vec![vec![ALT_LEFT, 0x0f]]);
        assert_eq!(taps(de, '\\'), vec![vec![SHIFT_LEFT, ALT_LEFT, 0x24]]);
        // US Mac: Option+E is the acute dead key.
        assert_eq!(
            taps(get("en-US-mac").unwrap(), 'é'),
            vec![vec![ALT_LEFT, 0x08], vec![0x08]]
        );
        for locale in locales() {
            for platform in PLATFORMS {
                assert!(
                    get(&format!("{locale}-{platform}")).is_some(),
                    "{locale}-{platform}"
                );
            }
        }
        assert_eq!(locales().count(), 23);
        assert_eq!(ids().count(), 69);
    }

    #[test]
    fn ids_resolve_with_legacy_defaults() {
        assert_eq!(get("").unwrap().id, "en-US-win");
        assert_eq!(get("en_US").unwrap().id, "en-US-win");
        assert_eq!(get("fr-CH").unwrap().id, "fr-CH-win");
        assert_eq!(get("fr-CH-linux").unwrap().id, "fr-CH-linux");
        assert!(get("en-us").is_none());
        assert!(get("xx-XX").is_none());
        assert!(get("de-DE-bsd").is_none());
        assert!(get("de-DE-win-win").is_none());
        assert_eq!(taps(get("en-US").unwrap(), '\n'), vec![vec![0x28]]);
        assert!(get("en-US").unwrap().get('\t').is_none());
    }

    #[test]
    fn json_lists_every_character_with_its_taps() {
        let de = get("de-DE").unwrap();
        let json: Value = serde_json::from_str(de.json()).unwrap();
        assert_eq!(json["id"], "de-DE-win");
        assert_eq!(json["name"], "German");
        let chars = json["chars"].as_object().unwrap();
        assert_eq!(chars.len(), de.chars().count());
        assert_eq!(
            chars["@"],
            serde_json::json!([{"key": "KeyQ", "altRight": true}])
        );
        assert_eq!(
            chars["â"],
            serde_json::json!([{"key": "Backquote"}, {"key": "KeyA"}])
        );
        assert_eq!(
            chars["\""],
            serde_json::json!([{"key": "Digit2", "shift": true}])
        );
    }
}
