// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! One display status, reduced on the UI thread from PID 1 and backend events.
//! PID 1's private peer socket is available before the system D-Bus daemon,
//! userdata mounts, or the backend. Polling it also survives missed signals.

use std::{cell::RefCell, collections::VecDeque, process::Stdio, time::Duration};

use crate::systemd::Connection;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::main_ui::{self, AppWindow, RuntimeStatus};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const PREPARE_UNIT: &str = "userdata-prepare.service";
const WATCHED_UNITS: &[&str] = &[
    "emergency.target",
    "rescue.target",
    PREPARE_UNIT,
    "userdata.mount",
    "leafkvm-server.service",
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct SystemSnapshot {
    booting: bool,
    emergency: bool,
    formatting: bool,
    backend_failed: bool,
    backend_running: bool,
}

impl Default for SystemSnapshot {
    fn default() -> Self {
        Self {
            booting: true,
            emergency: false,
            formatting: false,
            backend_failed: false,
            backend_running: false,
        }
    }
}

#[derive(Default)]
struct State {
    system: SystemSnapshot,
    backend_ready: bool,
    ever_connected: bool,
}

impl State {
    fn status(&self) -> RuntimeStatus {
        if self.system.formatting {
            RuntimeStatus::FactoryReset
        } else if self.system.emergency {
            RuntimeStatus::Emergency
        } else if self.backend_ready {
            RuntimeStatus::Ready
        } else if self.system.backend_failed {
            RuntimeStatus::BackendFailed
        } else if (self.system.booting || self.system.backend_running) && !self.ever_connected {
            RuntimeStatus::Starting
        } else {
            RuntimeStatus::BackendDisconnected
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn update(change: impl FnOnce(&mut State) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        STATE.with_borrow_mut(|state| {
            change(state);
            main_ui::apply_runtime_status(state.status());
        });
    });
}

/// Ready means the initial property replay has arrived, not just a handshake.
pub fn backend_ready() {
    update(|state| {
        state.backend_ready = true;
        state.ever_connected = true;
    });
}

pub fn backend_disconnected() {
    update(|state| {
        state.backend_ready = false;
        state.ever_connected = true;
    });
}

pub fn start(ui: slint::Weak<AppWindow>) {
    std::thread::spawn(monitor_systemd);
    tokio::spawn(follow_journal(ui));
}

fn snapshot(connection: &Connection) -> std::io::Result<SystemSnapshot> {
    let system_state = connection.manager_state()?;
    let mut state = SystemSnapshot {
        booting: matches!(system_state.as_str(), "initializing" | "starting"),
        emergency: system_state == "maintenance",
        ..Default::default()
    };
    for unit in connection.units(WATCHED_UNITS)? {
        let active = unit.active.as_str();
        match unit.name.as_str() {
            "emergency.target" | "rescue.target" => {
                state.emergency |= matches!(active, "active" | "activating");
            }
            PREPARE_UNIT => {
                state.emergency |= active == "failed";
                if active == "activating" {
                    state.formatting =
                        connection.service_status(&unit.path)? == "Formatting userdata";
                }
            }
            "userdata.mount" => state.emergency |= active == "failed",
            "leafkvm-server.service" => {
                state.backend_failed = active == "failed";
                // Keep showing startup until the first property replay arrives.
                state.backend_running = matches!(active, "active" | "activating");
            }
            _ => {}
        }
    }
    Ok(state)
}

fn monitor_systemd() {
    // A dedicated thread owns the synchronous sd-bus connection. Neither the
    // Slint thread nor Tokio's worker threads wait for PID 1. The connection
    // has a bounded method timeout and is recreated after any failure.
    let mut previous = None;
    let mut last_error = String::new();
    loop {
        let result: std::io::Result<()> = (|| {
            let connection = Connection::new()?;
            loop {
                let current = snapshot(&connection)?;
                connection.discard_signals()?;
                if previous.as_ref() != Some(&current) {
                    previous = Some(current.clone());
                    update(move |state| state.system = current);
                }
                last_error.clear();
                std::thread::sleep(POLL_INTERVAL);
            }
        })();
        if let Err(error) = result {
            let message = error.to_string();
            if last_error != message {
                log::warn!("Cannot poll systemd status (will retry): {message}");
                last_error = message;
            }
        }
        // Retain the last known system state while PID 1 reconnects. Backend
        // events continue to be reduced independently of this connection.
        std::thread::sleep(POLL_INTERVAL);
    }
}

async fn follow_journal(ui: slint::Weak<AppWindow>) {
    loop {
        let result: std::io::Result<()> = async {
            let mut child = tokio::process::Command::new("journalctl")
                .args([
                    "-b",
                    "-u",
                    PREPARE_UNIT,
                    "-o",
                    "cat",
                    "-q",
                    "-n",
                    "40",
                    "-f",
                    "--no-pager",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut tail = VecDeque::new();
            while let Some(line) = lines.next_line().await? {
                tail.push_back(line);
                if tail.len() > 40 {
                    tail.pop_front();
                }
                let text = tail
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join("\n");
                if ui
                    .upgrade_in_event_loop(move |ui| ui.set_reset_log(text.into()))
                    .is_err()
                {
                    return Ok(());
                }
            }
            child.wait().await?;
            Ok(())
        }
        .await;
        if let Err(error) = result {
            log::debug!("userdata journal: {error}");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
