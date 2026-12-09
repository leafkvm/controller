// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Restricted Rhai macros and server-side playback.

mod keyboard;
mod mouse;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use leafkvm_common::proto;
use prost::Message as _;
use rhai::{
    packages::{BasicArrayPackage, CorePackage, Package},
    Dynamic, Engine, EvalAltResult, ImmutableString, Module, NativeCallContext, OptimizationLevel,
    AST, INT,
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::{keymap, layouts, KeysDown};
use crate::properties::Bus;
use keyboard::constant_name;

// Playback can outlive an RPC future; retain its worker until it exits.
static RUN: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);

pub(super) const MAX_SOURCE_BYTES: usize = 16 * 1024;

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub(super) enum Error {
    RuntimeError(String),
    Script { line: u32, message: String },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RuntimeError(message) | Self::Script { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub(super) fn line(&self) -> u32 {
        match self {
            Self::Script { line, .. } => *line,
            _ => 0,
        }
    }

    fn from_rhai(error: Box<EvalAltResult>) -> Self {
        let inner = error.unwrap_inner();
        let line = inner
            .position()
            .line()
            .or(error.position().line())
            .unwrap_or(0) as u32;
        let message = match inner {
            EvalAltResult::ErrorTerminated(reason, _) => reason.to_string(),
            EvalAltResult::ErrorTooManyOperations(_) => "macro exceeded its operation limit".into(),
            _ => error.to_string(),
        };
        Self::Script { line, message }
    }
}

struct State {
    held: KeysDown,
    tap_down_ms: u32,
    tap_up_ms: u32,
    /// Guest layout for typing; `None` follows the device setting.
    layout: Option<&'static layouts::Layout>,
    type_delay_ms: u32,
    mouse: mouse::State,
    print_times: VecDeque<Instant>,
    progress_print_times: VecDeque<Instant>,
    print_progress: Option<(u32, u32)>,
}

#[derive(Clone)]
struct Actions {
    state: Arc<Mutex<State>>,
    output: Output,
}

#[derive(Clone)]
struct Output {
    generation: u64,
    out: mpsc::Sender<super::Cmd>,
    cancel: CancellationToken,
    paused: watch::Receiver<bool>,
    bus: Bus,
    meta: proto::MacroEvent,
    outgoing: Option<mpsc::Sender<Vec<u8>>>,
}

impl Actions {
    fn new(output: Output) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                held: KeysDown::RELEASED,
                tap_down_ms: 40,
                tap_up_ms: 50,
                layout: None,
                type_delay_ms: keyboard::DEFAULT_TYPE_DELAY_MS,
                mouse: mouse::State::default(),
                print_times: VecDeque::new(),
                progress_print_times: VecDeque::new(),
                print_progress: None,
            })),
            output,
        }
    }

    async fn ready(&self) -> Result<()> {
        let Output { cancel, paused, .. } = &self.output;
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let mut paused = paused.clone();
        if *paused.borrow_and_update() {
            let mouse_held = self.state.lock().unwrap().mouse.is_held();
            self.write(KeysDown::RELEASED).await?;
            if mouse_held {
                self.write_mouse(super::MacroMouse::Release).await?;
            }
            self.event(proto::MacroPhase::Paused);
            tokio::select! {
                _ = cancel.cancelled() => return Err(cancelled()),
                result = paused.wait_for(|value| !*value) => {
                    result.map_err(|_| Error::RuntimeError("macro pause channel closed".into()))?;
                }
            }
            let held = self.state.lock().unwrap().held;
            self.write(held).await?;
            if mouse_held {
                let report = self.state.lock().unwrap().mouse.report(0, 0);
                self.write_mouse(report).await?;
            }
            self.event(proto::MacroPhase::Resumed);
        }
        Ok(())
    }

    async fn wait(&self, milliseconds: u64) -> Result<()> {
        self.ready().await?;
        self.delay(milliseconds).await?;
        self.event(proto::MacroPhase::Progress);
        Ok(())
    }

    async fn write(&self, state: KeysDown) -> Result<()> {
        let Output {
            generation, out, ..
        } = &self.output;
        out.send(super::Cmd::MacroWrite(*generation, state))
            .await
            .map_err(|_| Error::RuntimeError("the input handler stopped".into()))
    }

    async fn delay(&self, milliseconds: u64) -> Result<()> {
        let Output { cancel, .. } = &self.output;
        tokio::select! {
            _ = cancel.cancelled() => Err(cancelled()),
            _ = tokio::time::sleep(Duration::from_millis(milliseconds)) => Ok(()),
        }
    }

    fn event(&self, phase: proto::MacroPhase) {
        let Output { bus, meta, .. } = &self.output;
        publish_event(bus, meta, phase, "");
    }

    fn cancel(&self) -> CancellationToken {
        self.output.cancel.clone()
    }

    fn name(&self) -> &str {
        &self.output.meta.name
    }
}

pub(super) async fn play(
    script: Vec<u8>,
    meta: proto::MacroEvent,
    generation: u64,
    bus: Bus,
    out: mpsc::Sender<super::Cmd>,
    cancel: CancellationToken,
    paused: watch::Receiver<bool>,
    outgoing: Option<mpsc::Sender<Vec<u8>>>,
) {
    publish_event(&bus, &meta, proto::MacroPhase::Started, "");
    let actions = Actions::new(Output {
        generation,
        out: out.clone(),
        cancel: cancel.clone(),
        paused,
        bus: bus.clone(),
        meta: meta.clone(),
        outgoing,
    });
    let result = run(&script, actions.clone()).await;
    let _ = actions.write(KeysDown::RELEASED).await;
    let _ = actions.write_mouse(super::MacroMouse::Release).await;
    let (phase, error) = if cancel.is_cancelled() {
        (proto::MacroPhase::Cancelled, String::new())
    } else if let Err(error) = result {
        (proto::MacroPhase::Failed, error.to_string())
    } else {
        (proto::MacroPhase::Finished, String::new())
    };
    let (finished, done) = tokio::sync::oneshot::channel();
    if out
        .send(super::Cmd::FinishMacro(generation, finished))
        .await
        .is_ok()
    {
        let _ = done.await;
    }
    publish_event(&bus, &meta, phase, &error);
}

pub(super) fn check_source_size(size: usize) -> Result<()> {
    if size > MAX_SOURCE_BYTES {
        return Err(Error::RuntimeError(
            "macro source exceeds the 16 KiB limit".into(),
        ));
    }
    Ok(())
}

/// Compile without executing user source or native input functions.
pub(super) async fn validate(script: &[u8]) -> Result<()> {
    check_source_size(script.len())?;
    let script = script.to_vec();
    tokio::task::spawn_blocking(move || compile(&engine(), &script).map(drop))
        .await
        .map_err(|_| Error::RuntimeError("macro compiler stopped".into()))?
}

fn compile(engine: &Engine, script: &[u8]) -> Result<AST> {
    check_source_size(script.len())?;
    let source = std::str::from_utf8(script)
        .map_err(|_| Error::RuntimeError("macro source must be UTF-8".into()))?;
    engine.compile(source).map_err(|error| Error::Script {
        line: error.position().line().unwrap_or(0) as u32,
        message: error.to_string(),
    })
}

fn engine() -> Engine {
    let mut engine = Engine::new_raw();
    CorePackage::new().register_into_engine(&mut engine);
    BasicArrayPackage::new().register_into_engine(&mut engine);
    engine.set_module_resolver(rhai::module_resolvers::DummyModuleResolver::new());
    for symbol in ["import", "eval", "debug"] {
        engine.disable_symbol(symbol);
    }
    engine.set_strict_variables(true);
    engine.set_fail_on_invalid_map_property(true);
    // Compilation must never invoke host functions through constant folding.
    engine.set_optimization_level(OptimizationLevel::None);
    engine.set_max_operations(1_000_000);
    engine.set_max_expr_depths(64, 32);
    engine.set_max_call_levels(32);
    engine.set_max_variables(64);
    engine.set_max_functions(64);
    engine.set_max_string_size(4096);
    engine.set_max_array_size(256);
    engine.set_max_map_size(64);
    let mut keys = Module::new();
    for &(name, usage) in keymap::KEYS {
        keys.set_var(constant_name(name), INT::from(usage));
    }
    engine.register_static_module("Key", keys.into());
    let mut buttons = Module::new();
    for (name, value) in [("LEFT", 1), ("RIGHT", 2), ("MIDDLE", 4)] {
        buttons.set_var(name, INT::from(value));
    }
    engine.register_static_module("Mouse", buttons.into());
    engine.register_static_module("keyboard", Module::new().into());
    engine.register_static_module("mouse", Module::new().into());
    engine
}

fn unsigned(value: INT) -> std::result::Result<u32, Box<EvalAltResult>> {
    u32::try_from(value).map_err(|_| "delay must be between 0 and 4294967295".into())
}

async fn run(script: &[u8], actions: Actions) -> Result<()> {
    check_source_size(script.len())?;
    let (reply, result) = tokio::sync::oneshot::channel();
    {
        let mut slot = RUN.lock().unwrap();
        if slot.as_ref().is_some_and(|task| !task.is_finished()) {
            return Err(Error::RuntimeError("a macro is already running".into()));
        }
        let script = script.to_vec();
        let runtime = tokio::runtime::Handle::current();
        *slot = Some(tokio::task::spawn_blocking(move || {
            let _ = reply.send(run_rhai(&script, actions, runtime));
        }));
    }
    result
        .await
        .map_err(|_| Error::RuntimeError("macro worker stopped".into()))?
}

fn run_rhai(script: &[u8], actions: Actions, runtime: tokio::runtime::Handle) -> Result<()> {
    let mut engine = engine();
    let printer = actions.clone();
    // Rhai calls this once per print expression, without waiting for a newline.
    engine.on_print(move |message| {
        let progress = printer.state.lock().unwrap().print_progress.take();
        print_message(&printer, message, progress);
    });
    let printer = actions.clone();
    engine.register_fn(
        "print",
        move |context: NativeCallContext,
              message: &str,
              cur_step: INT,
              all_step: INT|
              -> std::result::Result<ImmutableString, Box<EvalAltResult>> {
            at_call(context, || {
                let current = u32::try_from(cur_step)
                    .map_err(|_| "current step must be between 0 and 4294967295")?;
                let total = u32::try_from(all_step)
                    .map_err(|_| "total steps must be between 1 and 4294967295")?;
                if total == 0 || current > total {
                    return Err(
                        "progress requires 0 <= current step <= total steps and total steps > 0"
                            .into(),
                    );
                }
                // Rhai forwards every native print overload's string result to
                // on_print, even for multiple arguments. Attach counts there
                // so each call consumes exactly one progress report slot.
                printer.state.lock().unwrap().print_progress = Some((current, total));
                Ok(message.into())
            })
        },
    );
    engine.register_static_module(
        "keyboard",
        keyboard::module(actions.clone(), runtime.clone()).into(),
    );
    engine.register_static_module(
        "mouse",
        mouse::module(actions.clone(), runtime.clone()).into(),
    );
    for name in ["wait_ms", "wait_s"] {
        let action = actions.clone();
        let runtime = runtime.clone();
        engine.register_fn(
            name,
            move |value: INT| -> std::result::Result<(), Box<EvalAltResult>> {
                let milliseconds =
                    u64::from(unsigned(value)?) * if name == "wait_s" { 1000 } else { 1 };
                runtime
                    .block_on(action.wait(milliseconds))
                    .map_err(|error| error.to_string().into())
            },
        );
    }
    let cancel = actions.cancel();
    engine.on_progress(move |operations| {
        (operations % 1000 == 0 && cancel.is_cancelled()).then(|| Dynamic::from("macro cancelled"))
    });
    let mut ast = compile(&engine, script)?;
    ast.set_source(actions.name());
    engine.run_ast(&ast).map_err(Error::from_rhai)
}

fn at_call<T>(
    context: NativeCallContext,
    call: impl FnOnce() -> std::result::Result<T, Box<EvalAltResult>>,
) -> std::result::Result<T, Box<EvalAltResult>> {
    call().map_err(|mut error| {
        if error.position().is_none() {
            error.set_position(context.call_position());
        }
        error
    })
}

fn cancelled() -> Error {
    Error::RuntimeError("macro cancelled".into())
}

fn print_message(actions: &Actions, message: &str, progress: Option<(u32, u32)>) {
    let Some(events) = &actions.output.outgoing else {
        return;
    };
    // Keep room in the existing connection queue for responses and auth events.
    if events.capacity() <= (events.max_capacity() / 2).max(1) {
        return;
    }
    let mut state = actions.state.lock().unwrap();
    let (times, limit) = if progress.is_some() {
        (&mut state.progress_print_times, 5)
    } else {
        (&mut state.print_times, 3)
    };
    let now = Instant::now();
    while times
        .front()
        .is_some_and(|time| now.duration_since(*time) >= Duration::from_secs(1))
    {
        times.pop_front();
    }
    if times.len() >= limit {
        return;
    }
    let frame = proto::ServerMessage {
        msg: Some(proto::server_message::Msg::Event(proto::Event {
            event: Some(proto::event::Event::MacroEvent(proto::MacroEvent {
                message: Some(message.to_owned()),
                cur_step: progress.map(|(current, _)| current),
                all_step: progress.map(|(_, total)| total),
                phase: proto::MacroPhase::Progress as i32,
                ..actions.output.meta.clone()
            })),
        })),
    };
    if events.try_send(frame.encode_to_vec()).is_ok() {
        times.push_back(now);
    }
}

fn publish_event(bus: &Bus, meta: &proto::MacroEvent, phase: proto::MacroPhase, error: &str) {
    bus.event(proto::Event {
        event: Some(proto::event::Event::MacroEvent(proto::MacroEvent {
            phase: phase as i32,
            error: error.to_string(),
            message: None,
            cur_step: None,
            all_step: None,
            ..meta.clone()
        })),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    static PLAYBACK_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn report(frame: Vec<u8>) -> proto::MacroEvent {
        let decoded = proto::ServerMessage::decode(frame.as_slice()).unwrap();
        let Some(proto::server_message::Msg::Event(proto::Event {
            event: Some(proto::event::Event::MacroEvent(event)),
        })) = decoded.msg
        else {
            panic!("missing print report");
        };
        event
    }

    #[tokio::test]
    async fn progress_print_overloads_plain_print_and_remains_private() {
        let (out, _) = mpsc::channel(1);
        let mut playback = actions(out);
        let (events, mut received) = mpsc::channel(16);
        playback.output.outgoing = Some(events);
        let mut broadcasts = playback.output.bus.subscribe();
        execute(
            br#"print("start", 0, 20); print("half", 10, 20); print("done", 20, 20); print(42);"#,
            playback.clone(),
        )
        .await
        .unwrap();
        for (message, current, total) in [
            ("start", Some(0), Some(20)),
            ("half", Some(10), Some(20)),
            ("done", Some(20), Some(20)),
            ("42", None, None),
        ] {
            let event = report(received.try_recv().unwrap());
            assert_eq!(event.execution_id, "test");
            assert_eq!(event.message.as_deref(), Some(message));
            assert_eq!((event.cur_step, event.all_step), (current, total));
        }
        assert!(received.try_recv().is_err());
        assert!(broadcasts.try_recv().is_err());
        playback.event(proto::MacroPhase::Paused);
        let Some(proto::server_message::Msg::Event(proto::Event {
            event: Some(proto::event::Event::MacroEvent(public)),
        })) = broadcasts.try_recv().unwrap().msg
        else {
            panic!("missing lifecycle event");
        };
        assert_eq!(public.phase(), proto::MacroPhase::Paused);
        assert_eq!(public.message, None);
    }

    #[tokio::test]
    async fn plain_and_progress_print_have_independent_rolling_limits() {
        let (out, _) = mpsc::channel(1);
        let mut playback = actions(out);
        let (events, mut received) = mpsc::channel(32);
        playback.output.outgoing = Some(events);
        execute(
            br#"for n in 0..6 { print(n); print("progress", n, 6); }"#,
            playback.clone(),
        )
        .await
        .unwrap();
        for n in 0..5 {
            if n < 3 {
                assert_eq!(
                    report(received.try_recv().unwrap()).message,
                    Some(n.to_string())
                );
            }
            assert_eq!(report(received.try_recv().unwrap()).cur_step, Some(n));
        }
        assert!(received.try_recv().is_err());
        // Only the oldest slot in each one-second window has expired.
        {
            let mut state = playback.state.lock().unwrap();
            let now = Instant::now();
            for time in &mut state.print_times {
                *time = now;
            }
            for time in &mut state.progress_print_times {
                *time = now;
            }
            state.print_times[0] = now - Duration::from_secs(1);
            state.progress_print_times[0] = now - Duration::from_secs(1);
        }
        execute(
            br#"print("renewed"); print("drop"); print("progress", 1, 2); print("progress", 2, 2);"#,
            playback,
        ).await.unwrap();
        assert_eq!(
            report(received.try_recv().unwrap()).message.as_deref(),
            Some("renewed")
        );
        assert_eq!(report(received.try_recv().unwrap()).cur_step, Some(1));
        assert!(received.try_recv().is_err());
    }

    #[tokio::test]
    async fn reports_yield_to_control_traffic_and_closed_connections() {
        let (out, _) = mpsc::channel(1);
        let mut playback = actions(out);
        let (events, mut received) = mpsc::channel(8);
        playback.output.outgoing = Some(events.clone());
        execute(b"print(\"one\"); print(\"two\");", playback.clone())
            .await
            .unwrap();
        assert_eq!(
            received.len(),
            2,
            "each print expression must emit immediately"
        );
        received.try_recv().unwrap();
        received.try_recv().unwrap();
        // Simulate existing response/auth traffic occupying half the shared queue.
        for value in 0..4 {
            events.try_send(vec![value]).unwrap();
        }
        playback.state.lock().unwrap().print_times.clear();
        execute(
            b"print(\"skip when crowded\"); print(\"progress\", 1, 2);",
            playback.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            received.len(),
            4,
            "reports must leave capacity for control traffic"
        );
        for value in 0..4 {
            assert_eq!(received.try_recv().unwrap(), vec![value]);
        }
        drop(received);
        execute(b"print(\"disconnected\");", playback)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn playback_releases_mouse_on_success_failure_and_cancellation() {
        use crate::input::{Cmd, MacroMouse as M};
        let _guard = PLAYBACK_TEST.lock().await;
        for (source, should_cancel) in [
            ("mouse::press(Mouse::LEFT);", false),
            ("mouse::press(Mouse::LEFT); throw(\"failed\");", false),
            ("mouse::press(Mouse::LEFT); wait_s(60);", true),
        ] {
            while RUN
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|task| !task.is_finished())
            {
                tokio::task::yield_now().await;
            }
            let (out, mut writes) = mpsc::channel(16);
            let cancel = CancellationToken::new();
            let (_, pause) = watch::channel(false);
            let task = tokio::spawn(play(
                source.as_bytes().to_vec(),
                proto::MacroEvent::default(),
                7,
                Bus::new(),
                out,
                cancel.clone(),
                pause,
                None,
            ));
            let mut pressed = false;
            let mut released = false;
            loop {
                let cmd = tokio::time::timeout(Duration::from_secs(2), writes.recv())
                    .await
                    .unwrap()
                    .unwrap();
                match cmd {
                    Cmd::MacroMouse(7, M::Relative(0, 0, 1)) => {
                        pressed = true;
                        if should_cancel {
                            cancel.cancel();
                        }
                    }
                    Cmd::MacroMouse(7, M::Release) => released = true,
                    Cmd::FinishMacro(7, done) => {
                        assert!(pressed && released, "{source}");
                        let _ = done.send(());
                        break;
                    }
                    _ => {}
                }
            }
            task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn mouse_actions_preserve_drag_and_click_state() {
        use crate::input::{Cmd, MacroMouse as M};
        let (out, mut writes) = mpsc::channel(32);
        execute(
            br#"
            mouse::set_click_speed(0, 0);
            mouse::move_to(100, 200);
            mouse::press(Mouse::LEFT);
            mouse::move_to(300, 400);
            mouse::release(Mouse::LEFT);
            mouse::click(Mouse::RIGHT);
            mouse::scroll(0, -3);
            mouse::move_by(10, -5);
            mouse::press(Mouse::MIDDLE);
            mouse::release_all();
        "#,
            actions(out),
        )
        .await
        .unwrap();
        let mut reports = Vec::new();
        while let Ok(Cmd::MacroMouse(7, report)) = writes.try_recv() {
            reports.push(report);
        }
        assert_eq!(
            reports,
            vec![
                M::Absolute(100, 200, 0),
                M::Absolute(100, 200, 1),
                M::Absolute(300, 400, 1),
                M::Absolute(300, 400, 0),
                M::Absolute(300, 400, 2),
                M::Absolute(300, 400, 0),
                M::Wheel(0, -3, false),
                M::Relative(10, -5, 0),
                M::Relative(0, 0, 4),
                M::Relative(0, 0, 0),
            ]
        );
    }

    #[tokio::test]
    async fn changing_mouse_interfaces_releases_the_previous_interface() {
        use crate::input::{Cmd, MacroMouse as M};
        let (out, mut writes) = mpsc::channel(16);
        execute(
            b"mouse::press(Mouse::LEFT); mouse::move_to(100, 200); mouse::move_by(5, 0);",
            actions(out),
        )
        .await
        .unwrap();
        let mut reports = Vec::new();
        while let Ok(Cmd::MacroMouse(7, report)) = writes.try_recv() {
            reports.push(report);
        }
        assert_eq!(
            reports,
            vec![
                M::Relative(0, 0, 1),
                M::Release,
                M::Absolute(100, 200, 1),
                M::Release,
                M::Relative(5, 0, 1)
            ]
        );
    }

    #[tokio::test]
    async fn horizontal_scroll_without_move_preserves_relative_drag_state() {
        use crate::input::{Cmd, MacroMouse as M};
        let (out, mut writes) = mpsc::channel(16);
        execute(
            br#"
            mouse::scroll(1, 0);
            mouse::scroll(-2, 3);
            mouse::scroll(0, -1);
            mouse::press(Mouse::LEFT);
            mouse::scroll(2, -3);
            mouse::move_by(5, -2);
            mouse::release(Mouse::LEFT);
            mouse::scroll(0, 1);
        "#,
            actions(out),
        )
        .await
        .unwrap();
        let mut reports = Vec::new();
        while let Ok(Cmd::MacroMouse(7, report)) = writes.try_recv() {
            reports.push(report);
        }
        assert_eq!(
            reports,
            vec![
                M::Wheel(1, 0, false),
                M::Wheel(-2, 3, false),
                M::Wheel(0, -1, true),
                M::Relative(0, 0, 1),
                M::Wheel(2, -3, false),
                M::Relative(5, -2, 1),
                M::Relative(0, 0, 0),
                M::Wheel(0, 1, true),
            ]
        );
    }

    #[tokio::test]
    async fn mouse_button_arrays_combine_deduplicate_and_restore_held_buttons() {
        use crate::input::{Cmd, MacroMouse as M};
        let (out, mut writes) = mpsc::channel(16);
        execute(
            br#"
            mouse::set_click_speed(0, 0);
            mouse::press([Mouse::LEFT, Mouse::RIGHT, Mouse::LEFT]);
            mouse::release([Mouse::LEFT]);
            mouse::click([Mouse::LEFT, Mouse::MIDDLE]);
            mouse::release([Mouse::RIGHT]);
            mouse::click([Mouse::MIDDLE]);
        "#,
            actions(out),
        )
        .await
        .unwrap();
        let mut reports = Vec::new();
        while let Ok(Cmd::MacroMouse(7, report)) = writes.try_recv() {
            reports.push(report);
        }
        assert_eq!(
            reports,
            vec![
                M::Relative(0, 0, 3),
                M::Relative(0, 0, 2),
                M::Relative(0, 0, 7),
                M::Relative(0, 0, 2),
                M::Relative(0, 0, 0),
                M::Relative(0, 0, 4),
                M::Relative(0, 0, 0),
            ]
        );
    }

    #[tokio::test]
    async fn pause_releases_and_restores_held_inputs_before_next_step() {
        use crate::input::{Cmd, MacroMouse as M};
        let (out, mut writes) = mpsc::channel(16);
        let mut playback = actions(out);
        execute(
            b"keyboard::press([Key::A]); mouse::press(Mouse::LEFT);",
            playback.clone(),
        )
        .await
        .unwrap();
        assert!(matches!(writes.recv().await, Some(Cmd::MacroWrite(7, k)) if k.keys[0] == 0x04));
        assert!(matches!(
            writes.recv().await,
            Some(Cmd::MacroMouse(7, M::Relative(0, 0, 1)))
        ));
        let (paused, receiver) = watch::channel(true);
        playback.output.paused = receiver;
        let task = tokio::spawn(execute(b"mouse::move_by(10, 0);", playback));
        assert!(matches!(
            writes.recv().await,
            Some(Cmd::MacroWrite(7, KeysDown::RELEASED))
        ));
        assert!(matches!(
            writes.recv().await,
            Some(Cmd::MacroMouse(7, M::Release))
        ));
        paused.send(false).unwrap();
        task.await.unwrap().unwrap();
        assert!(matches!(writes.recv().await, Some(Cmd::MacroWrite(7, k)) if k.keys[0] == 0x04));
        assert!(matches!(
            writes.recv().await,
            Some(Cmd::MacroMouse(7, M::Relative(0, 0, 1)))
        ));
        assert!(matches!(
            writes.recv().await,
            Some(Cmd::MacroMouse(7, M::Relative(10, 0, 1)))
        ));
    }

    async fn execute(script: &[u8], actions: Actions) -> Result<()> {
        let source = script.to_vec();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || run_rhai(&source, actions, runtime))
            .await
            .unwrap()
    }

    fn actions(out: mpsc::Sender<super::super::Cmd>) -> Actions {
        let (_, paused) = watch::channel(false);
        Actions::new(Output {
            generation: 7,
            out,
            cancel: CancellationToken::new(),
            paused,
            bus: Bus::new(),
            meta: proto::MacroEvent {
                execution_id: "test".into(),
                phase: 0,
                name: "test".into(),
                paste: false,
                error: String::new(),
                ..Default::default()
            },
            outgoing: None,
        })
    }

    #[tokio::test]
    async fn rhai_api_writes_hid_states() {
        let (out, mut writes) = mpsc::channel(8);
        execute(
            b"keyboard::set_tap_speed(0, 0); keyboard::press([Key::A]); keyboard::release([Key::A]); keyboard::tap([Key::LEFT_CTRL, Key::C]);",
            actions(out),
        )
        .await
        .unwrap();
        let mut reports = Vec::new();
        while let Ok(super::super::Cmd::MacroWrite(generation, report)) = writes.try_recv() {
            assert_eq!(generation, 7);
            reports.push(report);
        }
        assert_eq!(reports.len(), 4);
        assert_eq!(reports[0].keys[0], 0x04);
        assert_eq!(reports[1], KeysDown::RELEASED);
        assert_eq!(reports[2].modifier, 0x01);
        assert_eq!(reports[2].keys[0], 0x06);
        assert_eq!(reports[3], KeysDown::RELEASED);
    }

    #[tokio::test]
    async fn concurrent_validation_does_not_claim_the_playback_slot() {
        let _guard = PLAYBACK_TEST.lock().await;
        while RUN
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            tokio::task::yield_now().await;
        }
        let (out, _rx) = mpsc::channel(1);
        let playback = actions(out.clone());
        let cancel = playback.cancel();
        let real = tokio::spawn(run(b"wait_s(60);", playback));
        while !RUN
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            tokio::task::yield_now().await;
        }
        assert!(run(b"", actions(out)).await.is_err());
        let validations: Vec<_> = (0..8).map(|_| tokio::spawn(validate(b"loop {}"))).collect();
        for validation in validations {
            validation.await.unwrap().unwrap();
        }
        cancel.cancel();
        assert!(real
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("cancelled"));
    }

    #[tokio::test]
    async fn validation_does_not_execute_waits_native_calls_or_loops() {
        tokio::time::timeout(
            Duration::from_secs(1),
            validate(b"wait_s(60); keyboard::tap([Key::A]); loop {}"),
        )
        .await
        .unwrap()
        .unwrap();
        let error = validate(b"keyboard::tap([Key::A]);\nif true {")
            .await
            .unwrap_err();
        assert_eq!(error.line(), 2);
    }

    #[tokio::test]
    async fn compilation_enforces_parser_limits() {
        let long = format!("wait_ms({});", vec!["1"; 7000].join("+"));
        assert!(validate(long.as_bytes())
            .await
            .unwrap_err()
            .to_string()
            .contains("complexity"));
        let deep = format!("wait_ms({}1{});", "(".repeat(1000), ")".repeat(1000));
        assert!(validate(deep.as_bytes())
            .await
            .unwrap_err()
            .to_string()
            .contains("complexity"));
    }

    #[tokio::test]
    async fn files_dynamic_eval_and_debug_are_unavailable() {
        for source in [
            "import \"/etc/passwd\" as data;",
            "eval(\"keyboard::tap([Key::A]);\");",
            "debug(1);",
        ] {
            assert!(validate(source.as_bytes()).await.is_err(), "{source}");
        }
    }

    #[tokio::test]
    async fn operations_recursion_and_container_sizes_are_bounded() {
        for (source, expected) in [
            ("loop {}", "operation limit"),
            ("fn again() { again(); } again();", "Stack overflow"),
            ("let a = []; for i in 0..300 { a.push(i); }", "too large"),
            ("let s = \"x\"; for i in 0..30 { s += s; }", "too large"),
        ] {
            let (out, _rx) = mpsc::channel(1);
            let error = execute(source.as_bytes(), actions(out)).await.unwrap_err();
            assert!(error.to_string().contains(expected), "{source}: {error}");
        }
    }

    #[tokio::test]
    async fn cancellation_interrupts_tight_loops() {
        let (out, _rx) = mpsc::channel(1);
        let playback = actions(out);
        playback.cancel().cancel();
        let error = tokio::time::timeout(Duration::from_secs(1), execute(b"loop {}", playback))
            .await
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }
}
