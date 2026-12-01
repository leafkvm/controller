// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Ownership, failure policy, and shutdown for long-lived daemon tasks.
//!
//! Tasks run in a [`JoinSet`] with an explicit [`OnExit`] policy (`Fatal`
//! exits the process; `Ignore` logs and continues; there is no auto-restart).
//! Shutdown cancels the shared [`CancellationToken`], drains up to
//! [`DRAIN_TIMEOUT`], and aborts stragglers. Only long-lived tasks belong
//! here; request-scoped work should use `tokio::spawn`.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::time::Duration;

use color_eyre::eyre;
use tokio::task::{Id, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// How long [`Supervisor::run`] waits for tasks to finish after shutdown is
/// requested before aborting the remainder.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// What a supervised task's exit means for the daemon.
#[derive(Clone, Copy, Debug)]
pub enum OnExit {
    /// The daemon cannot do its job without this task, so its exit takes the
    /// whole process down. The process supervisor outside is what brings it
    /// back.
    Fatal,
    /// Best-effort. Log the exit and keep going.
    Ignore,
}

/// Normalizes the many shapes of task return type down to "did it fail, and
/// why". Implemented for `()` and for any `Result<(), E>`.
pub trait TaskOutcome: Send + 'static {
    /// `Some(msg)` when the task stopped because of an error.
    fn failure(self) -> Option<String>;
}

impl TaskOutcome for () {
    fn failure(self) -> Option<String> {
        None
    }
}

impl<E> TaskOutcome for Result<(), E>
where
    E: fmt::Display + Send + 'static,
{
    fn failure(self) -> Option<String> {
        // `{:#}` so an eyre::Report contributes its whole cause chain rather
        // than just the outermost context line.
        self.err().map(|e| format!("{e:#}"))
    }
}

struct Entry {
    name: &'static str,
    policy: OnExit,
}

enum Exit {
    Returned,
    Failed(String),
    Panicked(String),
    Cancelled,
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Exit::Returned => write!(f, "returned"),
            Exit::Failed(msg) => write!(f, "failed: {msg}"),
            Exit::Panicked(msg) => write!(f, "panicked: {msg}"),
            Exit::Cancelled => write!(f, "was cancelled"),
        }
    }
}

#[derive(Default)]
pub struct Supervisor {
    set: JoinSet<Option<String>>,
    entries: HashMap<Id, Entry>,
    shutdown: CancellationToken,
}

impl Supervisor {
    pub fn new() -> Self {
        Self::default()
    }

    /// The daemon-wide shutdown token. Cancelled when the process should
    /// exit; long-lived tasks select on it and return cleanly.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }

    /// Supervise a task. `fut` may resolve to `()` or to a `Result<(), E>`;
    /// in the latter case the error is logged for you, so call sites don't
    /// need their own `if let Err(e) = … { warn!(…) }` wrapper.
    pub fn spawn<F>(&mut self, name: &'static str, policy: OnExit, fut: F)
    where
        F: Future + Send + 'static,
        F::Output: TaskOutcome,
    {
        let id = self.set.spawn(async move { fut.await.failure() }).id();
        self.entries.insert(id, Entry { name, policy });
    }

    /// Park until a [`OnExit::Fatal`] task stops or shutdown is requested,
    /// then drain. Returns `Ok(())` only for a requested, clean shutdown.
    pub async fn run(mut self) -> eyre::Result<()> {
        let fatal = loop {
            // Biased so that a task which cancels the token and then returns
            // (e.g. the signal handler) is reaped by drain(), not reported
            // here as an unexpected exit.
            let joined = tokio::select! {
                biased;
                _ = self.shutdown.cancelled() => break None,
                joined = self.set.join_next_with_id() => joined,
            };
            let Some(joined) = joined else {
                break Some(eyre::eyre!("every supervised task exited"));
            };

            let (id, exit) = reap(joined);
            let Some(entry) = self.entries.remove(&id) else {
                error!("supervisor lost track of task {id}, which {exit}");
                continue;
            };

            match entry.policy {
                OnExit::Fatal => break Some(eyre::eyre!("fatal task `{}` {}", entry.name, exit)),
                OnExit::Ignore => warn!("task `{}` {}", entry.name, exit),
            }
        };

        // Give the remaining tasks a chance to finish up before aborting
        // them, on the fatal path too (e.g. close listeners cleanly).
        self.shutdown.cancel();
        self.drain().await;

        match fatal {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    async fn drain(&mut self) {
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        loop {
            let joined = tokio::select! {
                joined = self.set.join_next_with_id() => joined,
                _ = tokio::time::sleep_until(deadline) => {
                    let stragglers: Vec<_> =
                        self.entries.values().map(|e| e.name).collect();
                    warn!("aborting tasks still running at shutdown: {stragglers:?}");
                    self.set.abort_all();
                    while self.set.join_next().await.is_some() {}
                    return;
                }
            };
            let Some(joined) = joined else { return };

            let (id, exit) = reap(joined);
            let name = self
                .entries
                .remove(&id)
                .map_or("<unknown>", |entry| entry.name);
            match exit {
                Exit::Returned => info!("task `{name}` finished during shutdown"),
                exit => warn!("task `{name}` {exit} during shutdown"),
            }
        }
    }
}

fn reap(joined: Result<(Id, Option<String>), tokio::task::JoinError>) -> (Id, Exit) {
    match joined {
        Ok((id, None)) => (id, Exit::Returned),
        Ok((id, Some(msg))) => (id, Exit::Failed(msg)),
        Err(e) if e.is_panic() => {
            let id = e.id();
            (id, Exit::Panicked(panic_message(e)))
        }
        Err(e) => (e.id(), Exit::Cancelled),
    }
}

/// Recover the `panic!` argument so the supervisor's log line says something
/// useful. The panic hook has already printed the backtrace at the point of
/// failure; this only adds the message to the task's own exit line.
fn panic_message(e: tokio::task::JoinError) -> String {
    let payload = e.into_panic();
    payload
        .downcast_ref::<&'static str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic payload>".to_owned())
}
