// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Exposes `/root/.ssh/authorized_keys` directly as a property, watched via
//! `properties::file_watch`.

use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;

use leafkvm_common::proto::{self, property::Prop};

use crate::config::atomic_write;
use crate::properties::file_watch;
use crate::properties::{PropertySource, Registry, SetError};

const AUTHORIZED_KEYS: &str = "/root/.ssh/authorized_keys";
/// sshd ignores an authorized_keys under a directory others can write.
const SSH_DIR_MODE: u32 = 0o700;

pub fn init(registry: &mut Registry) {
    // Give the watch a directory to attach to on a device nobody has ever
    // put a key on. Best effort — without it the property still reads,
    // only outside changes stop being live.
    let dir = ssh_dir();
    if let Err(e) = make_dir(dir) {
        tracing::debug!("cannot create {}: {e}", dir.display());
    }
    registry.register(Box::new(Source));
    file_watch::register(AUTHORIZED_KEYS, current);
}

fn ssh_dir() -> &'static Path {
    Path::new(AUTHORIZED_KEYS)
        .parent()
        .expect("authorized_keys path has a parent")
}

fn make_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(SSH_DIR_MODE)
        .create(dir)
}

/// Absent or unreadable files report empty keys.
fn current() -> Prop {
    let authorized_keys = match std::fs::read_to_string(AUTHORIZED_KEYS) {
        Ok(keys) => keys,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("cannot read {AUTHORIZED_KEYS}: {e}");
            }
            String::new()
        }
    };
    Prop::SshKeys(proto::SshKeys { authorized_keys })
}

struct Source;

impl PropertySource for Source {
    fn number(&self) -> u32 {
        Prop::SshKeys(Default::default()).number()
    }

    fn current(&self) -> Option<Prop> {
        Some(current())
    }

    /// Stored verbatim: the wire type says "contents of authorized_keys",
    /// and sshd is the authority on what parses. Writing the file is also
    /// what makes the new value reach clients, via the `properties::file_watch` watch.
    fn set(&self, value: Prop) -> Result<(), SetError> {
        let Prop::SshKeys(value) = value else {
            return Err(SetError::Invalid(
                "property value has the wrong type".to_string(),
            ));
        };
        let dir = ssh_dir();
        make_dir(dir)
            .map_err(|e| SetError::Failed(format!("failed to create {}: {e}", dir.display())))?;
        atomic_write(Path::new(AUTHORIZED_KEYS), value.authorized_keys.as_bytes())
            .map_err(|e| SetError::Failed(format!("failed to write {AUTHORIZED_KEYS}: {e}")))
    }
}
