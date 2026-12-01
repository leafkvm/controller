// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! One realtime client session, transport-agnostic.
//!
//! Both WebSocket and WebRTC RPC channels shovel raw binary messages
//! into `incoming` and writes everything from `outgoing` back to the
//! client, closing both on disconnect. Everything else — on-connect
//! property burst, request dispatch, event/property fan-out — happens
//! here, so all realtime transports behave identically.
//!
//! `subscribe = false` turns the server-push side off entirely: no burst,
//! no update/event fan-out, only responses to this client's own requests.

use leafkvm_common::proto::{self, client_message::Msg};
use prost::Message as _;
use tokio::sync::{broadcast, mpsc};

use crate::auth::Tier;
use crate::dispatch::{self, AppState, Caller};

pub async fn run(
    state: AppState,
    caller: Caller,
    subscribe: bool,
    mut incoming: mpsc::Receiver<Vec<u8>>,
    outgoing: mpsc::Sender<Vec<u8>>,
) {
    let input = crate::input::Source::new();

    if !subscribe {
        // Push-free session: requests and input only. Dropping `input`
        // on disconnect still releases any keys this connection holds.
        while let Some(frame) = incoming.recv().await {
            if handle_frame(&state, &caller, &input, &frame, &outgoing, subscribe)
                .await
                .is_err()
            {
                return;
            }
        }
        return;
    }

    // Subscribe before snapshotting so no update slips between the two.
    let mut updates = state.bus.subscribe();
    if burst(&state, caller.tier, &outgoing).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            frame = incoming.recv() => {
                let Some(frame) = frame else { return };
                if handle_frame(&state, &caller, &input, &frame, &outgoing, subscribe).await.is_err() {
                    return;
                }
            }
            update = updates.recv() => match update {
                // One bus for everyone; what this caller's tier may not
                // receive is dropped here.
                Ok(msg) if !visible(caller.tier, &msg) => {}
                Ok(msg) => {
                    if send(&outgoing, &msg).await.is_err() {
                        return;
                    }
                }
                // Fell behind the bus. Property updates are last-write-
                // wins, so a fresh burst resynchronizes; skipped events
                // are lost, which every event consumer must tolerate.
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("session lagged {n} broadcasts, resyncing");
                    if burst(&state, caller.tier, &outgoing).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}

async fn burst(state: &AppState, tier: Tier, outgoing: &mpsc::Sender<Vec<u8>>) -> Result<(), ()> {
    for property in state.registry.snapshot() {
        let msg = proto::ServerMessage {
            msg: Some(proto::server_message::Msg::PropertyUpdate(property)),
        };
        if visible(tier, &msg) {
            send(outgoing, &msg).await?;
        }
    }
    Ok(())
}

/// Whether a pushed message may reach a session of `tier`: property updates
/// and events carry their minimum tier as the `(leafkvm.tier)` option of
/// their oneof arm. Everything else is not filtered here.
fn visible(tier: Tier, msg: &proto::ServerMessage) -> bool {
    use proto::server_message::Msg;
    let required = match &msg.msg {
        Some(Msg::PropertyUpdate(proto::Property { prop: Some(prop) })) => prop.tier(),
        Some(Msg::Event(proto::Event { event: Some(event) })) => event.tier(),
        _ => return true,
    };
    tier.allows(Tier::from(required))
}

async fn handle_frame(
    state: &AppState,
    caller: &Caller,
    input: &crate::input::Source,
    frame: &[u8],
    outgoing: &mpsc::Sender<Vec<u8>>,
    subscribe: bool,
) -> Result<(), ()> {
    match proto::ClientMessage::decode(frame) {
        Ok(proto::ClientMessage {
            msg: Some(Msg::Request(request)),
        }) => {
            let response =
                dispatch::handle(state, caller, request, subscribe.then_some(outgoing)).await;
            let msg = proto::ServerMessage {
                msg: Some(proto::server_message::Msg::Response(response)),
            };
            send(outgoing, &msg).await
        }
        Ok(proto::ClientMessage {
            msg: Some(Msg::Input(report)),
        }) => {
            // Fire-and-forget: an insufficient tier drops silently, like
            // the wire contract says (no id, no Response).
            if caller.tier.allows(Tier::Control) {
                input.submit(report);
            }
            Ok(())
        }
        Ok(proto::ClientMessage { msg: None }) => Ok(()),
        Err(e) => {
            tracing::warn!("dropping undecodable client message: {e}");
            Ok(())
        }
    }
}

async fn send(outgoing: &mpsc::Sender<Vec<u8>>, msg: &proto::ServerMessage) -> Result<(), ()> {
    outgoing.send(msg.encode_to_vec()).await.map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::server_message::Msg;

    fn property(prop: proto::property::Prop) -> proto::ServerMessage {
        proto::ServerMessage {
            msg: Some(Msg::PropertyUpdate(proto::Property { prop: Some(prop) })),
        }
    }

    fn event(event: proto::event::Event) -> proto::ServerMessage {
        proto::ServerMessage {
            msg: Some(Msg::Event(proto::Event { event: Some(event) })),
        }
    }

    #[test]
    fn filters_by_tier() {
        use proto::event::Event;
        use proto::property::Prop;

        let wlan = property(Prop::WlanConfig(Default::default()));
        let keys = property(Prop::KeysDownState(Default::default()));
        let video = property(Prop::VideoInputState(Default::default()));
        let tailscale = event(Event::TailscaleCommandEvent(Default::default()));
        let files = event(Event::FilesChanged(Default::default()));
        let macros = event(Event::MacroEvent(Default::default()));

        assert!(!visible(Tier::ReadOnly, &wlan));
        assert!(!visible(Tier::Control, &wlan));
        assert!(visible(Tier::Full, &wlan));
        assert!(!visible(Tier::ReadOnly, &keys));
        assert!(visible(Tier::Control, &keys));
        assert!(visible(Tier::ReadOnly, &video));
        assert!(!visible(Tier::Control, &tailscale));
        assert!(visible(Tier::Full, &tailscale));
        assert!(!visible(Tier::ReadOnly, &files));
        assert!(visible(Tier::Control, &files));
        assert!(!visible(Tier::ReadOnly, &macros));
        assert!(visible(Tier::Control, &macros));
        assert!(visible(Tier::ReadOnly, &proto::ServerMessage { msg: None }));
    }
}
