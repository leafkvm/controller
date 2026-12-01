// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! PoE power status, reported by the kernel as an input switch on the
//! `poe_status` evdev device.

use color_eyre::eyre;
use leafkvm_common::proto::{self, property::Prop};
use leafkvm_evdev::codes::SW_LINEIN_INSERT;
use tokio_util::sync::CancellationToken;

use super::state;
use crate::properties::Bus;
use crate::utils::evdev_switch;

pub async fn run(bus: Bus, shutdown: CancellationToken) -> eyre::Result<()> {
    evdev_switch::run("poe_status", SW_LINEIN_INSERT, shutdown, |powered| {
        state::publish(&state::POE_POWERED, powered, &bus, |powered| {
            Prop::PoeStatus(proto::PoeStatus { powered })
        })
    })
    .await
}
