// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use super::{unsigned, Actions, Result};
use crate::input::KeysDown;
use leafkvm_common::proto;
use rhai::{Array, EvalAltResult, Module, NativeCallContext, INT};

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
    keyboard
}
