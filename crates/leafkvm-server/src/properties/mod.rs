// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The property system (see proto.proto): server-owned values pushed to
//! every client on connect and broadcast on change — except lazy sources
//! ([`PropertySource::lazy`]), which nothing watches or pushes unasked:
//! they are read fresh only when a request_property names them, and the
//! value goes back in that request's response only.
//!
//! Sources behind the `Property.prop` oneof come in four kinds:
//!   - config-backed: fields of `DeviceConfig`. set_property validates and
//!     writes through `config::edit`; persistence and broadcast follow
//!     from the store.
//!   - store-backed read-only views (saved_wlan_networks).
//!   - runtime: owned by subsystems (video, network state, metrics, ...),
//!     registered as `PropertySource`s by each subsystem.
//!   - file-backed: the value *is* a file elsewhere in the system
//!     (`/userdata/netled.off`), which `current` reads live and a
//!     setter writes through.
//!
//! All broadcasting funnels through watchers rather than setters:
//! [`broadcast_changes`] diffs the config/profile stores, subsystem tasks
//! publish their runtime state, and [`file_watch`] watches file-backed
//! properties via inotify.

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::future::BoxFuture;
use leafkvm_common::proto::{self, property::Prop};

mod config_props;
pub mod file_watch;

pub use config_props::broadcast_changes;

// ---- Broadcast bus ---------------------------------------------------------

/// Fan-out of server-initiated messages (property updates and events) to
/// every connected client. Cheap to clone.
#[derive(Clone)]
pub struct Bus {
    tx: tokio::sync::broadcast::Sender<proto::ServerMessage>,
}

impl Bus {
    pub fn new() -> Self {
        Self {
            tx: tokio::sync::broadcast::channel(64).0,
        }
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<proto::ServerMessage> {
        self.tx.subscribe()
    }

    pub fn property(&self, prop: Prop) {
        self.send(proto::server_message::Msg::PropertyUpdate(
            proto::Property { prop: Some(prop) },
        ));
    }

    pub fn event(&self, event: proto::Event) {
        self.send(proto::server_message::Msg::Event(event));
    }

    fn send(&self, msg: proto::server_message::Msg) {
        // An error only means no client is connected.
        let _ = self.tx.send(proto::ServerMessage { msg: Some(msg) });
    }
}

// ---- Sources ---------------------------------------------------------------

#[derive(Debug)]
pub enum SetError {
    /// Not a settable property number.
    Unknown,
    ReadOnly,
    /// The client sent something the server will not accept.
    Invalid(String),
    /// The value was fine but the write did not go through.
    #[cfg_attr(not(feature = "device"), allow(dead_code))]
    Failed(String),
}

impl std::fmt::Display for SetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetError::Unknown => write!(f, "unknown property"),
            SetError::ReadOnly => write!(f, "property is read-only"),
            SetError::Invalid(reason) | SetError::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

/// Why [`Registry::get`] has no value to give.
#[derive(Debug)]
pub enum GetError {
    /// Not a `Property.prop` field number at all.
    Unknown,
    /// A property of the protocol this server has no source for (yet).
    NotImplemented,
    /// The source exists but has no value: not known yet, or an
    /// [`AsyncPropertySource`] that did not answer in time.
    Unavailable,
}

/// A lazy property whose value can only be produced with I/O — a socket
/// round-trip to another daemon — which the synchronous
/// [`PropertySource::current`] cannot do.
///
/// Registered separately (see [`Registry::register_async`]) because it has
/// nothing to offer the on-connect burst; request_property awaits it
/// (bounded by [`ASYNC_READ_TIMEOUT`]), which stalls only the requesting
/// session.
pub type AsyncPropertySource = fn() -> BoxFuture<'static, Prop>;

/// How long request_property waits for an [`AsyncPropertySource`].
const ASYNC_READ_TIMEOUT: Duration = Duration::from_secs(3);

pub trait PropertySource: Send + Sync {
    /// Field number in `Property.prop`.
    fn number(&self) -> u32;
    /// Mirrors `[(leafkvm.lazy) = true]` on the arm: out of the
    /// on-connect burst; `current` runs only when a client reads the
    /// property with request_property.
    fn lazy(&self) -> bool {
        false
    }
    /// Current value; None = not known yet, skipped in the burst.
    fn current(&self) -> Option<Prop>;
    fn set(&self, _value: Prop) -> Result<(), SetError> {
        Err(SetError::ReadOnly)
    }
}

// ---- Registry --------------------------------------------------------------

pub struct Registry {
    sources: BTreeMap<u32, Box<dyn PropertySource>>,
    async_sources: BTreeMap<u32, AsyncPropertySource>,
}

impl Registry {
    pub fn new() -> Self {
        let mut registry = Self {
            sources: BTreeMap::new(),
            async_sources: BTreeMap::new(),
        };
        config_props::register(&mut registry);
        registry
    }

    /// Register a subsystem-owned source (runtime state).
    pub fn register(&mut self, source: Box<dyn PropertySource>) {
        assert!(!self.async_sources.contains_key(&source.number()));
        let prev = self.sources.insert(source.number(), source);
        assert!(prev.is_none(), "duplicate property source");
    }

    /// Register an I/O-backed lazy property (see [`AsyncPropertySource`]).
    /// The number is passed explicitly because there is no value to read
    /// it off.
    #[cfg_attr(not(feature = "device"), allow(dead_code))] // only reachable with the `device` feature so far
    pub fn register_async(&mut self, number: u32, fetch: AsyncPropertySource) {
        assert!(!self.sources.contains_key(&number));
        let prev = self.async_sources.insert(number, fetch);
        assert!(prev.is_none(), "duplicate property source");
    }

    /// Everything for the on-connect burst (lazy sources excluded), in
    /// ascending field number.
    pub fn snapshot(&self) -> Vec<proto::Property> {
        self.sources
            .values()
            .filter(|s| !s.lazy())
            .filter_map(|s| s.current())
            .map(|prop| proto::Property { prop: Some(prop) })
            .collect()
    }

    /// Handle set_property. On success the new value reaches clients from
    /// whatever watches the thing that was written — [`broadcast_changes`]
    /// for the stores, [`file_watch`] for the file-backed
    /// properties — never from here.
    pub fn set(&self, value: Prop) -> Result<(), SetError> {
        let source = self.sources.get(&value.number()).ok_or(SetError::Unknown)?;
        source.set(value)
    }

    /// Handle request_property: the current value of one property, lazy
    /// or not, for the requester alone — nothing is broadcast.
    pub async fn get(&self, number: u32) -> Result<Prop, GetError> {
        if let Some(source) = self.sources.get(&number) {
            return source.current().ok_or(GetError::Unavailable);
        }
        if let Some(fetch) = self.async_sources.get(&number) {
            return tokio::time::timeout(ASYNC_READ_TIMEOUT, fetch())
                .await
                .map_err(|_| GetError::Unavailable);
        }
        if Prop::name_of(number).is_some() {
            Err(GetError::NotImplemented)
        } else {
            Err(GetError::Unknown)
        }
    }
}
