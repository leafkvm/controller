// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Application channels shared by WebSocket and WebRTC. Adapters carry
//! whole messages; each endpoint owns its task and cancels it on drop.
use leafkvm_common::proto::{self, client_message::Msg};
use prost::Message as _;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::{
    auth::Tier,
    dispatch::{AppState, Caller},
    input,
};

pub const QUEUE_CAPACITY: usize = 16;
pub const MAX_MESSAGE: usize = 1024 * 1024;

/// What a transport that cannot wait (WebRTC) does with a message when
/// the handler's inbound queue is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowPolicy {
    Drop,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rpc { subscribe: bool },
    Input,
    Hid,
    Terminal,
}
impl Kind {
    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "rpc" => Some(Self::Rpc { subscribe: true }),
            "input" | "input-reliable" | "input-abs" => Some(Self::Input),
            "hid" => Some(Self::Hid),
            "terminal" => Some(Self::Terminal),
            _ => None,
        }
    }
    pub fn allowed(self, caller: &Caller) -> bool {
        caller.tier.allows(match self {
            Self::Rpc { .. } => Tier::ReadOnly,
            Self::Input | Self::Hid => Tier::Control,
            Self::Terminal => Tier::Full,
        })
    }
    pub fn fragmented(self) -> bool {
        !matches!(self, Self::Input)
    }
    /// Input is lossy by contract and an RPC request times out on the
    /// client, but a terminal byte stream must not lose bytes.
    pub fn overflow(self) -> OverflowPolicy {
        match self {
            Self::Rpc { .. } | Self::Input | Self::Hid => OverflowPolicy::Drop,
            Self::Terminal => OverflowPolicy::Close,
        }
    }
    /// Inbound queue depth. RPC requests are dispatched one at a time, so
    /// pipelined requests wait here behind a slow one.
    pub fn queue_capacity(self) -> usize {
        match self {
            Self::Rpc { .. } | Self::Hid => 64,
            _ => QUEUE_CAPACITY,
        }
    }
}

pub struct Endpoint {
    pub incoming: mpsc::Sender<Vec<u8>>,
    pub outgoing: mpsc::Receiver<Vec<u8>>,
    cancel: CancellationToken,
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub fn open(
    kind: Kind,
    state: AppState,
    mut caller: Caller,
    local_gui: bool,
) -> Result<Endpoint, &'static str> {
    if !kind.allowed(&caller) {
        // Both transports refuse silently on the wire (a close frame or a
        // closed data channel): without this line "the gamepad does nothing"
        // has nothing in the log to point at.
        warn!(
            channel = ?kind,
            tier = ?caller.tier,
            "refusing channel: caller tier is too low"
        );
        return Err("channel requires a higher access tier");
    }
    let (incoming, in_rx) = mpsc::channel(kind.queue_capacity());
    let (out_tx, outgoing) = mpsc::channel(QUEUE_CAPACITY);
    // A child of the token's revocation signal: revoking the token ends
    // the channel like dropping its endpoint does.
    let cancel = caller.revoked.child_token();
    caller.connection = Some(cancel.clone());
    let lifetime = cancel.clone();
    tokio::spawn(async move {
        // Registration has the same lifetime as its RPC channel.
        let _gui = (local_gui && matches!(kind, Kind::Rpc { .. }))
            .then(|| crate::gui::register(out_tx.clone()));
        match kind {
            Kind::Terminal => {
                crate::terminal::run(in_rx, out_tx, lifetime.clone()).await;
            }
            Kind::Hid => {
                crate::usb::run_hid_channel(in_rx, out_tx, lifetime.clone()).await;
            }
            _ => tokio::select! {
                _ = lifetime.cancelled() => {},
                _ = async {
                    match kind {
                        Kind::Rpc { subscribe } => super::session::run(state, caller, subscribe, in_rx, out_tx).await,
                        Kind::Input => { let _outgoing = out_tx; run_input(in_rx).await },
                        _ => unreachable!(),
                    }
                } => {},
            },
        }
        lifetime.cancel();
    });
    Ok(Endpoint {
        incoming,
        outgoing,
        cancel,
    })
}

async fn run_input(mut incoming: mpsc::Receiver<Vec<u8>>) {
    let source = input::Source::new();
    while let Some(frame) = incoming.recv().await {
        if let Ok(proto::ClientMessage {
            msg: Some(Msg::Input(report)),
        }) = proto::ClientMessage::decode(&*frame)
        {
            source.submit(report);
        }
    }
}
