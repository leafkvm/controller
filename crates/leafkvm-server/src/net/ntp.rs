// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Persistent timesyncd override. The caller serializes applies with APPLY_MUTEX.

/// Strip configuration syntax, leaving address interpretation to timesyncd.
/// Apply this when accepting settings and when reading an edited config.json.
pub fn sanitize_servers(servers: &[String]) -> Vec<String> {
    servers
        .iter()
        .filter_map(|server| {
            let server: String = server
                .chars()
                .filter(|c| {
                    !c.is_control() && !c.is_whitespace() && !matches!(c, '\'' | '"' | '\\')
                })
                .collect();
            (!server.is_empty()).then_some(server)
        })
        .collect()
}

#[cfg_attr(not(feature = "device"), allow(dead_code))]
fn override_config(servers: &[String]) -> Option<String> {
    let servers = sanitize_servers(servers);
    (!servers.is_empty()).then(|| format!("[Time]\nNTP=\nNTP={}\n", servers.join(" ")))
}

#[cfg(feature = "device")]
fn write_override(dir: &std::path::Path, servers: &[String]) -> color_eyre::eyre::Result<bool> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let content = override_config(servers);
    let path = dir.join("90-leafkvm-override.conf");
    if let Some(content) = content {
        if std::fs::read_to_string(&path).is_ok_and(|old| old == content) {
            return Ok(false);
        }
        // Same-directory rename stays atomic through the directory bind mount.
        // timesyncd runs as an unprivileged user, so this file must be readable.
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path)?;
    } else {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        }
    }
    std::fs::File::open(dir)?.sync_all()?;
    Ok(true)
}

#[cfg(feature = "device")]
pub async fn apply(servers: &[String]) -> color_eyre::eyre::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    // Restart once at process startup too: a previous process may have died
    // between persisting the file and asking timesyncd to read it.
    static RESTART_PENDING: AtomicBool = AtomicBool::new(true);
    let changed = write_override(
        std::path::Path::new("/etc/systemd/timesyncd.conf.d"),
        servers,
    )?;
    if changed {
        RESTART_PENDING.store(true, Ordering::Relaxed);
    }
    if RESTART_PENDING.load(Ordering::Relaxed) {
        crate::sys::dbus::reset_failed_service("systemd-timesyncd.service").await?;
        crate::sys::dbus::restart_service("systemd-timesyncd.service").await?;
        RESTART_PENDING.store(false, Ordering::Relaxed);
    }
    Ok(())
}
