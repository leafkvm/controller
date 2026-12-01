// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Network activity LED.
//!
//! `/userdata/netled.off` is the only source of truth: the systemd unit
//! conditions on it at boot, and anyone with a shell can create or delete
//! it behind the server's back. So the server keeps no copy of the value —
//! it reads the file every time and writes it through on set — and
//! `properties::file_watch` watches the file so a change reaches clients
//! whoever made it.

use std::path::Path;

use leafkvm_common::proto::{self, property::Prop};

use crate::properties::file_watch;
use crate::properties::{PropertySource, Registry, SetError};
use crate::sys::dbus;

const NETLED_SERVICE: &str = "netled.service";
const DISABLE_FILE: &str = "/userdata/netled.off";

pub fn init(registry: &mut Registry) {
    registry.register(Box::new(Source));
    file_watch::register(DISABLE_FILE, current);
}

/// Read the file. A free function because `properties::file_watch` needs it too.
fn current() -> Prop {
    Prop::NetLed(proto::NetLed {
        enabled: !Path::new(DISABLE_FILE).exists(),
    })
}

struct Source;

impl PropertySource for Source {
    fn number(&self) -> u32 {
        Prop::NetLed(Default::default()).number()
    }

    fn current(&self) -> Option<Prop> {
        Some(current())
    }

    fn set(&self, value: Prop) -> Result<(), SetError> {
        let Prop::NetLed(value) = value else {
            return Err(SetError::Invalid(
                "property value has the wrong type".to_string(),
            ));
        };
        set_marker(value.enabled)?;
        sync_service(value.enabled);
        Ok(())
    }
}

/// Persist the marker (also triggers the `properties::file_watch` broadcast).
fn set_marker(enabled: bool) -> Result<(), SetError> {
    let failed = |what: &str, e: std::io::Error| {
        SetError::Failed(format!("failed to {what} {DISABLE_FILE}: {e}"))
    };
    if enabled {
        match std::fs::remove_file(DISABLE_FILE) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(failed("remove", e)),
        }
    } else {
        std::fs::write(DISABLE_FILE, b"disabled\n").map_err(|e| failed("write", e))?;
        std::fs::File::open(DISABLE_FILE)
            .and_then(|f| f.sync_all())
            .map_err(|e| failed("sync", e))
    }
}

/// Apply the marker immediately; detached and log-only since durable state is
/// already committed.
fn sync_service(enabled: bool) {
    tokio::spawn(async move {
        let res = if enabled {
            dbus::start_service(NETLED_SERVICE).await
        } else {
            dbus::stop_service(NETLED_SERVICE).await
        };
        if let Err(e) = res {
            tracing::warn!("failed to update {NETLED_SERVICE}: {e:#}");
        }
    });
}
