// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use rhai::{Array, EvalAltResult, Module, NativeCallContext, INT};

use super::{Actions, Result};
use crate::input::MacroMouse;

pub(super) struct State {
    buttons: u8,
    position: Option<(i32, i32)>,
    relative: bool,
    down_ms: u32,
    up_ms: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            buttons: 0,
            position: None,
            relative: true,
            down_ms: 40,
            up_ms: 50,
        }
    }
}

impl State {
    pub(super) fn is_held(&self) -> bool {
        self.buttons != 0
    }
    pub(super) fn report(&self, dx: i32, dy: i32) -> MacroMouse {
        match self.position.filter(|_| !self.relative) {
            Some((x, y)) => MacroMouse::Absolute(x, y, self.buttons),
            None => MacroMouse::Relative(dx, dy, self.buttons),
        }
    }
}

impl Actions {
    pub(super) async fn write_mouse(&self, report: MacroMouse) -> Result<()> {
        self.output
            .out
            .send(crate::input::Cmd::MacroMouse(
                self.output.generation,
                report,
            ))
            .await
            .map_err(|_| super::Error::RuntimeError("the input handler stopped".into()))
    }

    async fn mouse_move(&self, x: i32, y: i32, relative: bool) -> Result<()> {
        self.ready().await?;
        let (switching, report) = {
            let mut state = self.state.lock().unwrap();
            let mouse = &mut state.mouse;
            let switching = mouse.buttons != 0 && mouse.relative != relative;
            mouse.relative = relative;
            if !relative {
                mouse.position = Some((x, y));
            }
            (switching, mouse.report(x, y))
        };
        if switching {
            self.write_mouse(MacroMouse::Release).await?;
        }
        self.write_mouse(report).await?;
        self.event(leafkvm_common::proto::MacroPhase::Progress);
        Ok(())
    }

    async fn mouse_buttons(&self, button: u8, press: bool) -> Result<()> {
        self.ready().await?;
        let report = {
            let mut state = self.state.lock().unwrap();
            if press {
                state.mouse.buttons |= button;
            } else {
                state.mouse.buttons &= !button;
            }
            state.mouse.report(0, 0)
        };
        self.write_mouse(report).await?;
        self.event(leafkvm_common::proto::MacroPhase::Progress);
        Ok(())
    }

    async fn mouse_click(&self, button: u8) -> Result<()> {
        self.ready().await?;
        let (held, down, up) = {
            let state = self.state.lock().unwrap();
            (state.mouse.buttons, state.mouse.down_ms, state.mouse.up_ms)
        };
        self.mouse_buttons(button, true).await?;
        self.delay(u64::from(down)).await?;
        let report = {
            let mut state = self.state.lock().unwrap();
            state.mouse.buttons = held;
            state.mouse.report(0, 0)
        };
        self.write_mouse(report).await?;
        self.delay(u64::from(up)).await?;
        Ok(())
    }

    async fn mouse_button_action(&self, name: &str, buttons: u8) -> Result<()> {
        match name {
            "click" => self.mouse_click(buttons).await,
            "press" => self.mouse_buttons(buttons, true).await,
            _ => self.mouse_buttons(buttons, false).await,
        }
    }

    async fn mouse_scroll(&self, x: i32, y: i32) -> Result<()> {
        self.ready().await?;
        let relative = {
            let state = self.state.lock().unwrap();
            state.mouse.relative || state.mouse.position.is_none()
        };
        // Horizontal pan uses a separate wheel-only HID report. It does not
        // move the pointer or change the interface holding the mouse buttons.
        self.write_mouse(MacroMouse::Wheel(x, y, relative && x == 0))
            .await?;
        self.event(leafkvm_common::proto::MacroPhase::Progress);
        Ok(())
    }
}

fn bounded(
    value: INT,
    min: i32,
    max: i32,
    name: &str,
) -> std::result::Result<i32, Box<EvalAltResult>> {
    i32::try_from(value)
        .ok()
        .filter(|value| (min..=max).contains(value))
        .ok_or_else(|| format!("{name} must be between {min} and {max}").into())
}

fn button(value: INT) -> std::result::Result<u8, Box<EvalAltResult>> {
    bounded(value, 1, 7, "mouse button mask").map(|value| value as u8)
}

fn button_list(values: Array) -> std::result::Result<u8, Box<EvalAltResult>> {
    if values.is_empty() {
        return Err("select at least one mouse button".into());
    }
    values.into_iter().try_fold(0, |mask, value| {
        let value = value
            .try_cast::<INT>()
            .ok_or("mouse button must be an integer")?;
        if !matches!(value, 1 | 2 | 4) {
            return Err("mouse button must be LEFT, RIGHT, or MIDDLE".into());
        }
        Ok(mask | value as u8)
    })
}

pub(super) fn module(actions: Actions, runtime: tokio::runtime::Handle) -> Module {
    let mut module = Module::new();
    let state = actions.state.clone();
    module.set_native_fn(
        "set_click_speed",
        move |context: NativeCallContext,
              down: INT,
              up: INT|
              -> std::result::Result<(), Box<EvalAltResult>> {
            super::at_call(context, || {
                let (down, up) = (super::unsigned(down)?, super::unsigned(up)?);
                let mut state = state.lock().unwrap();
                state.mouse.down_ms = down;
                state.mouse.up_ms = up;
                Ok(())
            })
        },
    );
    for (name, relative) in [("move_to", false), ("move_by", true)] {
        let actions = actions.clone();
        let runtime = runtime.clone();
        module.set_native_fn(
            name,
            move |context: NativeCallContext,
                  x: INT,
                  y: INT|
                  -> std::result::Result<(), Box<EvalAltResult>> {
                super::at_call(context, || {
                    let (min, max) = if relative { (-127, 127) } else { (0, 32767) };
                    let (x, y) = (
                        bounded(x, min, max, "mouse X")?,
                        bounded(y, min, max, "mouse Y")?,
                    );
                    runtime
                        .block_on(actions.mouse_move(x, y, relative))
                        .map_err(|error| error.to_string().into())
                })
            },
        );
    }
    for name in ["press", "release", "click"] {
        let action = actions.clone();
        let handle = runtime.clone();
        module.set_native_fn(
            name,
            move |context: NativeCallContext,
                  values: Array|
                  -> std::result::Result<(), Box<EvalAltResult>> {
                super::at_call(context, || {
                    let buttons = button_list(values)?;
                    handle
                        .block_on(action.mouse_button_action(name, buttons))
                        .map_err(|error| error.to_string().into())
                })
            },
        );
        // Also accept a scalar button or bit mask.
        let actions = actions.clone();
        let runtime = runtime.clone();
        module.set_native_fn(
            name,
            move |context: NativeCallContext,
                  value: INT|
                  -> std::result::Result<(), Box<EvalAltResult>> {
                super::at_call(context, || {
                    let button = button(value)?;
                    runtime
                        .block_on(actions.mouse_button_action(name, button))
                        .map_err(|error| error.to_string().into())
                })
            },
        );
    }
    let action = actions.clone();
    let handle = runtime.clone();
    module.set_native_fn(
        "release_all",
        move |context: NativeCallContext| -> std::result::Result<(), Box<EvalAltResult>> {
            super::at_call(context, || {
                handle
                    .block_on(action.mouse_buttons(7, false))
                    .map_err(|error| error.to_string().into())
            })
        },
    );
    module.set_native_fn(
        "scroll",
        move |context: NativeCallContext,
              x: INT,
              y: INT|
              -> std::result::Result<(), Box<EvalAltResult>> {
            super::at_call(context, || {
                let (x, y) = (
                    bounded(x, -127, 127, "scroll X")?,
                    bounded(y, -127, 127, "scroll Y")?,
                );
                runtime
                    .block_on(actions.mouse_scroll(x, y))
                    .map_err(|error| error.to_string().into())
            })
        },
    );
    module
}
