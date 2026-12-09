// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The `keyboard` module of the macro sandbox.
//!
//! `press`, `release`, `tap` and `release_all` send key positions
//! (`Key::*` usages) as they are. `type` and `shortcut` work with
//! characters instead, looked up in the guest's keyboard layout (see
//! [`layouts`]):
//!
//! - `keyboard::type(text)` / `keyboard::type([text, ...])` types the
//!   text key by key, exactly like the web UI's paste did: an accent dead
//!   key first if needed, then the key with Shift/AltGr, then Space if the
//!   character is a dead key itself, each tap followed by the type delay.
//!   Every character is checked first; if the layout lacks any, it throws
//!   and lists them without typing anything. Progress is reported every
//!   ten characters and at the end.
//! - `keyboard::unsupported(text | [text, ...])` returns the characters
//!   the layout lacks, once each, in order of appearance.
//! - `keyboard::shortcut("ctrl+shift+t")` taps one combination: modifier
//!   words plus at most one key, which is a key name (`Enter`, `F5`,
//!   `KeyZ`, aliases like `esc` or `pgdn`: the physical key) or a single
//!   character (`z`, `/`: whichever key types it in the layout, with the
//!   layout's Shift/AltGr). A literal `+` is written `plus`.
//! - `keyboard::set_layout(id)` picks the layout ("de-DE") for the rest
//!   of the macro instead of the `keyboard_layout` device setting.
//! - `keyboard::set_type_delay(ms)` sets the wait after each tap of
//!   `type` (default [`DEFAULT_TYPE_DELAY_MS`]); the taps themselves use
//!   `set_tap_speed`.

use std::collections::HashSet;

use super::{unsigned, Actions, Error, Result};
use crate::input::layouts::{self, Combo, Layout};
use crate::input::{keymap, KeysDown};
use leafkvm_common::proto;
use rhai::{Array, EvalAltResult, ImmutableString, Module, NativeCallContext, INT};

/// With the default 40/50 ms taps a plain character takes 140 ms, the
/// pace of the web UI's paste defaults (20/20 ms taps, 100 ms delay).
pub(super) const DEFAULT_TYPE_DELAY_MS: u32 = 50;

type RhaiResult<T> = std::result::Result<T, Box<EvalAltResult>>;

/// Modifier words for `shortcut`: the left-hand keys, plus AltGr.
const MODIFIERS: &[(&str, u8)] = &[
    ("ctrl", 0xe0),
    ("control", 0xe0),
    ("shift", 0xe1),
    ("alt", 0xe2),
    ("option", 0xe2),
    ("altgr", 0xe6),
    ("meta", 0xe3),
    ("cmd", 0xe3),
    ("command", 0xe3),
    ("win", 0xe3),
    ("super", 0xe3),
];

/// Short key names for `shortcut`, on top of the `Key` names.
const ALIASES: &[(&str, &str)] = &[
    ("esc", "Escape"),
    ("del", "Delete"),
    ("ins", "Insert"),
    ("up", "ArrowUp"),
    ("down", "ArrowDown"),
    ("left", "ArrowLeft"),
    ("right", "ArrowRight"),
    ("pgup", "PageUp"),
    ("pgdn", "PageDown"),
    ("prtsc", "PrintScreen"),
    // Not HID's rarely used Return (0x9e): Return is the Enter key.
    ("return", "Enter"),
];

impl Actions {
    pub(super) async fn down(&self, keys: Vec<u8>) -> Result<()> {
        self.ready().await?;
        let report = {
            let mut state = self.state.lock().unwrap();
            press(&mut state.held, &keys);
            state.held
        };
        self.write(report).await?;
        self.event(proto::MacroPhase::Progress);
        Ok(())
    }

    pub(super) async fn up(&self, keys: Vec<u8>) -> Result<()> {
        self.ready().await?;
        let report = {
            let mut state = self.state.lock().unwrap();
            release(&mut state.held, &keys);
            state.held
        };
        self.write(report).await?;
        self.event(proto::MacroPhase::Progress);
        Ok(())
    }

    pub(super) async fn up_all(&self) -> Result<()> {
        self.ready().await?;
        self.state.lock().unwrap().held = KeysDown::RELEASED;
        self.write(KeysDown::RELEASED).await?;
        self.event(proto::MacroPhase::Progress);
        Ok(())
    }

    pub(super) async fn tap(&self, keys: Vec<u8>) -> Result<()> {
        self.ready().await?;
        let (pressed, held, down_ms, up_ms) = {
            let state = self.state.lock().unwrap();
            let mut pressed = state.held;
            press(&mut pressed, &keys);
            (pressed, state.held, state.tap_down_ms, state.tap_up_ms)
        };
        self.write(pressed).await?;
        self.delay(u64::from(down_ms)).await?;
        self.write(held).await?;
        self.delay(u64::from(up_ms)).await?;
        self.event(proto::MacroPhase::Progress);
        Ok(())
    }

    /// The guest layout: `set_layout`'s, else the device setting.
    fn layout(&self) -> RhaiResult<&'static Layout> {
        if let Some(layout) = self.state.lock().unwrap().layout {
            return Ok(layout);
        }
        let id = crate::config::read()
            .keyboard_layout
            .as_ref()
            .map(|layout| layout.layout.clone())
            .unwrap_or_default();
        layouts::get(&id).ok_or_else(|| {
            format!(
                "the device keyboard layout {id:?} is not supported; \
                 call keyboard::set_layout with one of {}",
                supported()
            )
            .into()
        })
    }

    async fn type_combos(&self, combos: &[&Combo]) -> Result<()> {
        let total = u32::try_from(combos.len())
            .map_err(|_| Error::RuntimeError("text is too long".into()))?;
        let delay = u64::from(self.state.lock().unwrap().type_delay_ms);
        let message = if self.output.meta.paste {
            "Paste text"
        } else {
            "Type text"
        };
        for (current, combo) in (1..).zip(combos) {
            for tap in combo.iter() {
                self.tap(tap.usages()).await?;
                self.wait(delay).await?;
            }
            if current % 10 == 0 || current == total {
                super::print_message(self, message, Some((current, total)));
            }
        }
        Ok(())
    }
}

fn type_texts(
    action: &Actions,
    runtime: &tokio::runtime::Handle,
    texts: &[ImmutableString],
) -> RhaiResult<()> {
    let combos = plan(action.layout()?, texts)?;
    runtime
        .block_on(action.type_combos(&combos))
        .map_err(|error| error.to_string().into())
}

fn supported() -> String {
    let locales = layouts::locales().collect::<Vec<_>>().join(", ");
    format!("{locales} (Windows), or one with -win, -linux or -mac")
}

fn strings(values: Array) -> RhaiResult<Vec<ImmutableString>> {
    values
        .into_iter()
        .map(|value| {
            value
                .into_immutable_string()
                .map_err(|_| "expected a string or an array of strings".into())
        })
        .collect()
}

/// Characters of `texts` that `layout` cannot type, once each, in order.
fn unsupported(layout: &Layout, texts: &[ImmutableString]) -> Vec<char> {
    let mut seen = HashSet::new();
    texts
        .iter()
        .flat_map(|text| text.chars())
        .filter(|&char| layout.get(char).is_none() && seen.insert(char))
        .collect()
}

/// Every character's taps, or an error naming the ones the layout lacks.
fn plan<'a>(layout: &'a Layout, texts: &[ImmutableString]) -> RhaiResult<Vec<&'a Combo>> {
    let missing = unsupported(layout, texts);
    if !missing.is_empty() {
        const SHOWN: usize = 20;
        let mut list = missing
            .iter()
            .take(SHOWN)
            .map(|char| format!("{char:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        if missing.len() > SHOWN {
            list += &format!(" and {} more", missing.len() - SHOWN);
        }
        return Err(format!("keyboard layout {} cannot type {list}", layout.id).into());
    }
    Ok(texts
        .iter()
        .flat_map(|text| text.chars())
        .filter_map(|char| layout.get(char))
        .collect())
}

/// The usages `shortcut` taps for `spec`, e.g. "ctrl+shift+t".
fn shortcut(spec: &str, layout: impl Fn() -> RhaiResult<&'static Layout>) -> RhaiResult<Vec<u8>> {
    let mut modifiers = Vec::new();
    let mut key = None;
    for token in spec.split('+').map(str::trim) {
        if token.is_empty() {
            return Err(format!(
                "shortcut {spec:?} has an empty key; write a literal + as \"plus\""
            )
            .into());
        }
        let lower = token.to_ascii_lowercase();
        if let Some(&(_, usage)) = MODIFIERS.iter().find(|(name, _)| *name == lower) {
            modifiers.push(usage);
            continue;
        }
        let name = ALIASES
            .iter()
            .find(|(alias, _)| *alias == lower)
            .map_or(token, |&(_, name)| name);
        let usages = if let Some(usage) = keymap::usage_ignore_case(name) {
            if modifier_mask(usage).is_some() {
                modifiers.push(usage);
                continue;
            }
            vec![usage]
        } else {
            let mut chars = token.chars();
            let char = match (chars.next(), chars.next()) {
                _ if lower == "plus" => '+',
                (Some(char), None) => char,
                _ => return Err(format!("unknown key {token:?} in shortcut {spec:?}").into()),
            };
            character(layout()?, char, spec)?
        };
        if key.replace(usages).is_some() {
            return Err(format!("shortcut {spec:?} has more than one non-modifier key").into());
        }
    }
    Ok(modifiers
        .into_iter()
        .chain(key.into_iter().flatten())
        .collect())
}

/// The key that types `char` (letters ignoring case), with the layout's
/// Shift/AltGr; characters that need several taps cannot be shortcuts.
fn character(layout: &Layout, char: char, spec: &str) -> RhaiResult<Vec<u8>> {
    let mut lower = char.to_lowercase();
    let lower = match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => char,
    };
    let id = layout.id;
    let combo = layout
        .get(lower)
        .or_else(|| layout.get(char))
        .ok_or_else(|| format!("keyboard layout {id} cannot type {char:?} in shortcut {spec:?}"))?;
    match combo {
        [tap] => Ok(tap.usages()),
        _ => Err(format!(
            "{char:?} takes more than one key tap on keyboard layout {id}; \
             it cannot be part of shortcut {spec:?}"
        )
        .into()),
    }
}

fn key_usages(values: Array) -> std::result::Result<Vec<u8>, Box<EvalAltResult>> {
    values
        .into_iter()
        .map(|value| {
            let value = value
                .try_cast::<INT>()
                .ok_or("key usage must be an integer")?;
            u8::try_from(value).map_err(|_| "key usage must be between 0 and 255".into())
        })
        .collect()
}

pub(super) fn press(state: &mut KeysDown, keys: &[u8]) {
    for &usage in keys {
        if let Some(mask) = modifier_mask(usage) {
            state.modifier |= mask;
        } else if usage != 0 && !state.keys.contains(&usage) {
            if let Some(slot) = state.keys.iter_mut().find(|slot| **slot == 0) {
                *slot = usage;
            }
        }
    }
}

pub(super) fn release(state: &mut KeysDown, keys: &[u8]) {
    for &usage in keys {
        if let Some(mask) = modifier_mask(usage) {
            state.modifier &= !mask;
        } else if let Some(index) = state.keys.iter().position(|key| *key == usage) {
            state.keys[index..].rotate_left(1);
            state.keys[state.keys.len() - 1] = 0;
        }
    }
}

fn modifier_mask(usage: u8) -> Option<u8> {
    (0xe0..=0xe7).contains(&usage).then(|| 1 << (usage - 0xe0))
}

pub(super) fn constant_name(name: &str) -> String {
    match name {
        "AltLeft" => return "LEFT_ALT".into(),
        "AltRight" | "AltGr" => return "RIGHT_ALT".into(),
        "ControlLeft" => return "LEFT_CTRL".into(),
        "ControlRight" => return "RIGHT_CTRL".into(),
        "MetaLeft" | "Compose" => return "LEFT_META".into(),
        "MetaRight" => return "RIGHT_META".into(),
        "ShiftLeft" => return "LEFT_SHIFT".into(),
        "ShiftRight" => return "RIGHT_SHIFT".into(),
        _ => {}
    }
    if let Some(letter) = name.strip_prefix("Key") {
        if letter.len() == 1 && letter.as_bytes()[0].is_ascii_uppercase() {
            return letter.into();
        }
    }
    let mut output = String::new();
    let mut previous_was_lowercase = false;
    for character in name.chars() {
        if character.is_ascii_uppercase() && previous_was_lowercase {
            output.push('_');
        }
        output.push(character.to_ascii_uppercase());
        previous_was_lowercase = character.is_ascii_lowercase();
    }
    output
}

pub(super) fn module(actions: Actions, runtime: tokio::runtime::Handle) -> Module {
    let mut keyboard = Module::new();
    let state = actions.state.clone();
    keyboard.set_native_fn(
        "set_tap_speed",
        move |context: NativeCallContext,
              down: INT,
              up: INT|
              -> std::result::Result<(), Box<EvalAltResult>> {
            super::at_call(context, || {
                let (down, up) = (unsigned(down)?, unsigned(up)?);
                let mut state = state.lock().unwrap();
                state.tap_down_ms = down;
                state.tap_up_ms = up;
                Ok(())
            })
        },
    );
    for name in ["press", "release", "tap"] {
        let action = actions.clone();
        let runtime = runtime.clone();
        keyboard.set_native_fn(
            name,
            move |context: NativeCallContext,
                  values: Array|
                  -> std::result::Result<(), Box<EvalAltResult>> {
                super::at_call(context, || {
                    let keys = key_usages(values)?;
                    runtime
                        .block_on(async {
                            match name {
                                "press" => action.down(keys).await,
                                "release" => action.up(keys).await,
                                _ => action.tap(keys).await,
                            }
                        })
                        .map_err(|error| error.to_string().into())
                })
            },
        );
    }
    let action = actions.clone();
    let handle = runtime.clone();
    keyboard.set_native_fn(
        "release_all",
        move |context: NativeCallContext| -> std::result::Result<(), Box<EvalAltResult>> {
            super::at_call(context, || {
                handle
                    .block_on(action.up_all())
                    .map_err(|error| error.to_string().into())
            })
        },
    );
    let state = actions.state.clone();
    keyboard.set_native_fn(
        "set_layout",
        move |context: NativeCallContext, id: ImmutableString| -> RhaiResult<()> {
            super::at_call(context, || {
                let layout = layouts::get(&id).ok_or_else(|| {
                    format!("unknown keyboard layout {id:?}; use one of {}", supported())
                })?;
                state.lock().unwrap().layout = Some(layout);
                Ok(())
            })
        },
    );
    let state = actions.state.clone();
    keyboard.set_native_fn(
        "set_type_delay",
        move |context: NativeCallContext, delay: INT| -> RhaiResult<()> {
            super::at_call(context, || {
                state.lock().unwrap().type_delay_ms = unsigned(delay)?;
                Ok(())
            })
        },
    );
    let action = actions.clone();
    let handle = runtime.clone();
    keyboard.set_native_fn(
        "type",
        move |context: NativeCallContext, text: ImmutableString| -> RhaiResult<()> {
            super::at_call(context, || type_texts(&action, &handle, &[text]))
        },
    );
    let action = actions.clone();
    let handle = runtime.clone();
    keyboard.set_native_fn(
        "type",
        move |context: NativeCallContext, texts: Array| -> RhaiResult<()> {
            super::at_call(context, || type_texts(&action, &handle, &strings(texts)?))
        },
    );
    let action = actions.clone();
    keyboard.set_native_fn(
        "unsupported",
        move |context: NativeCallContext, text: ImmutableString| -> RhaiResult<Array> {
            super::at_call(context, || {
                let missing = unsupported(action.layout()?, &[text]);
                Ok(missing
                    .into_iter()
                    .map(|char| char.to_string().into())
                    .collect())
            })
        },
    );
    let action = actions.clone();
    keyboard.set_native_fn(
        "unsupported",
        move |context: NativeCallContext, texts: Array| -> RhaiResult<Array> {
            super::at_call(context, || {
                let missing = unsupported(action.layout()?, &strings(texts)?);
                Ok(missing
                    .into_iter()
                    .map(|char| char.to_string().into())
                    .collect())
            })
        },
    );
    let action = actions;
    keyboard.set_native_fn(
        "shortcut",
        move |context: NativeCallContext, spec: ImmutableString| -> RhaiResult<()> {
            super::at_call(context, || {
                let keys = shortcut(&spec, || action.layout())?;
                runtime
                    .block_on(action.tap(keys))
                    .map_err(|error| error.to_string().into())
            })
        },
    );
    keyboard
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: u8 = 0xe0;
    const SHIFT: u8 = 0xe1;
    const ALT: u8 = 0xe2;
    const META: u8 = 0xe3;
    const ALT_GR: u8 = 0xe6;

    fn keys(spec: &str, id: &str) -> RhaiResult<Vec<u8>> {
        shortcut(spec, || Ok(layouts::get(id).unwrap()))
    }

    /// The character `shortcut` looks up for `char`: letters in lower case.
    fn lookup(layout: &Layout, char: char) -> &Combo {
        let lower: Vec<char> = char.to_lowercase().collect();
        match lower[..] {
            [lower] if layout.get(lower).is_some() => layout.get(lower).unwrap(),
            _ => layout.get(char).unwrap(),
        }
    }

    #[test]
    fn shortcut_presses_each_single_tap_character_with_its_modifiers() {
        let mut refused = 0;
        for id in layouts::ids() {
            let layout = layouts::get(id).unwrap();
            let mut simple = 0;
            for (char, _) in layout.chars() {
                let token = match char {
                    '+' => "plus".to_string(),
                    // Trimmed away; such keys go by name ("space", "enter").
                    char if char.is_whitespace() => continue,
                    char => char.to_string(),
                };
                let spec = format!("ctrl+{token}");
                let combo = lookup(layout, char);
                let result = keys(&spec, id);
                if let [tap] = combo {
                    let mut expected = vec![CTRL];
                    expected.extend(tap.shift().then_some(SHIFT));
                    expected.extend(tap.alt());
                    expected.push(tap.key);
                    assert_eq!(result.unwrap(), expected, "{id} {spec:?}");
                    simple += 1;
                } else {
                    let error = result.unwrap_err().to_string();
                    assert!(
                        error.contains("more than one key tap"),
                        "{id} {spec:?}: {error}"
                    );
                    refused += 1;
                }
            }
            assert!(simple > 90, "{id}: {simple} single-tap characters");
        }
        assert!(refused > 100, "{refused} accented or dead-key characters");
    }

    #[test]
    fn shortcut_names_aliases_and_characters() {
        for (spec, layout, expected) in [
            ("ctrl+z", "en-US", vec![CTRL, 0x1d]),
            // Characters go through the layout: QWERTZ, AZERTY.
            ("ctrl+z", "de-DE", vec![CTRL, 0x1c]),
            ("ctrl+a", "fr-FR", vec![CTRL, 0x14]),
            ("ctrl+Z", "de-DE", vec![CTRL, 0x1c]),
            ("Ctrl+Shift+T", "en-US", vec![CTRL, SHIFT, 0x17]),
            ("ctrl+/", "en-US", vec![CTRL, 0x38]),
            ("ctrl+/", "de-DE", vec![CTRL, SHIFT, 0x24]),
            ("ctrl+@", "de-DE", vec![CTRL, ALT_GR, 0x14]),
            ("ctrl+plus", "en-US", vec![CTRL, SHIFT, 0x2e]),
            ("ctrl+plus", "de-DE", vec![CTRL, 0x30]),
            (" ctrl + z ", "en-US", vec![CTRL, 0x1d]),
            // Key names are physical keys whatever the layout.
            ("KeyZ", "de-DE", vec![0x1d]),
            ("ctrl+keyz", "de-DE", vec![CTRL, 0x1d]),
            ("ctrl+alt+delete", "de-DE", vec![CTRL, ALT, 0x4c]),
            ("control+option+del", "en-US", vec![CTRL, ALT, 0x4c]),
            ("cmd+c", "en-US", vec![META, 0x06]),
            ("command+space", "en-US", vec![META, 0x2c]),
            ("win+r", "en-US", vec![META, 0x15]),
            ("super", "en-US", vec![META]),
            ("meta", "en-US", vec![META]),
            ("altgr+e", "de-DE", vec![ALT_GR, 0x08]),
            ("alt+shift", "en-US", vec![ALT, SHIFT]),
            ("ControlRight+x", "en-US", vec![0xe4, 0x1b]),
            ("ctrl+ShiftRight", "en-US", vec![CTRL, 0xe5]),
            ("F5", "en-US", vec![0x3e]),
            ("alt+f4", "en-US", vec![ALT, 0x3d]),
            ("shift+F24", "en-US", vec![SHIFT, 0x73]),
            ("Enter", "en-US", vec![0x28]),
            ("return", "en-US", vec![0x28]),
            ("esc", "en-US", vec![0x29]),
            ("tab", "en-US", vec![0x2b]),
            ("shift+tab", "en-US", vec![SHIFT, 0x2b]),
            ("backspace", "en-US", vec![0x2a]),
            ("space", "en-US", vec![0x2c]),
            ("ins", "en-US", vec![0x49]),
            ("home", "en-US", vec![0x4a]),
            ("end", "en-US", vec![0x4d]),
            ("pgup", "en-US", vec![0x4b]),
            ("pgdn", "en-US", vec![0x4e]),
            ("PageDown", "en-US", vec![0x4e]),
            ("up", "en-US", vec![0x52]),
            ("down", "en-US", vec![0x51]),
            ("left", "en-US", vec![0x50]),
            ("shift+right", "en-US", vec![SHIFT, 0x4f]),
            ("prtsc", "en-US", vec![0x46]),
        ] {
            assert_eq!(keys(spec, layout).unwrap(), expected, "{spec} on {layout}");
        }
    }

    #[test]
    fn shortcut_names_need_no_layout() {
        let unsupported = || Err::<&'static Layout, _>("no layout".into());
        assert_eq!(
            shortcut("ctrl+alt+delete", unsupported).unwrap(),
            vec![CTRL, ALT, 0x4c]
        );
        assert!(shortcut("ctrl+c", unsupported)
            .unwrap_err()
            .to_string()
            .contains("no layout"));
    }

    #[test]
    fn shortcut_rejects_what_it_cannot_press_in_one_tap() {
        for (spec, layout, error) in [
            ("", "en-US", "empty key"),
            ("ctrl+", "en-US", "empty key"),
            ("ctrl++", "en-US", "\"plus\""),
            ("ctrl+ ", "en-US", "empty key"),
            ("ctrl+foo", "en-US", "unknown key \"foo\""),
            ("ctrl+Prt Sc", "en-US", "unknown key"),
            ("a+b", "en-US", "more than one non-modifier key"),
            ("ctrl+enter+f5", "en-US", "more than one non-modifier key"),
            ("ctrl+é", "en-US", "cannot type 'é'"),
            ("ctrl+😀", "de-DE", "cannot type"),
            // Dead keys and accented characters take several taps.
            ("ctrl+^", "de-DE", "more than one key tap"),
            ("ctrl+Â", "de-CH", "more than one key tap"),
            ("ctrl+ö", "cs-CZ", "more than one key tap"),
        ] {
            let message = keys(spec, layout).unwrap_err().to_string();
            assert!(message.contains(error), "{spec:?} on {layout}: {message}");
        }
    }

    #[test]
    fn unsupported_characters_are_listed_once_in_order() {
        let en = layouts::get("en-US").unwrap();
        let texts: Vec<ImmutableString> = vec!["aä€".into(), "ä😀b\t".into(), "".into()];
        assert_eq!(unsupported(en, &texts), vec!['ä', '€', '😀', '\t']);
        assert!(unsupported(en, &["Hello, world!\n".into()]).is_empty());
        let message = plan(en, &texts).unwrap_err().to_string();
        assert!(
            message.contains("keyboard layout en-US-win cannot type 'ä', '€', '😀', '\\t'"),
            "{message}"
        );
        let many: String = ('ㄱ'..='ㅎ').collect();
        let message = plan(en, &[many.into()]).unwrap_err().to_string();
        assert!(message.ends_with("'ㅄ' and 10 more"), "{message}");
        let plan = plan(en, &["aA".into(), "".into(), "\n".into()]).unwrap();
        let taps: Vec<Vec<Vec<u8>>> = plan
            .iter()
            .map(|combo| combo.iter().map(|tap| tap.usages()).collect())
            .collect();
        assert_eq!(
            taps,
            vec![vec![vec![0x04]], vec![vec![SHIFT, 0x04]], vec![vec![0x28]]]
        );
    }
}
