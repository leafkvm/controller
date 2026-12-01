// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! The device time zone.
//!
//! One IANA name, `DeviceConfig.system.timezone.timezone`. Unset means UTC
//! and, to the frontend, "never configured" (it then offers the browser's
//! zone); an explicit "UTC" is a different state and is left alone. This
//! module resolves the name against the on-board tzdata, hands the result
//! to the in-process consumers (the jiggler's cron schedule, the
//! device-local clock) through a watch channel, and mirrors it into the OS
//! for everything else (`date`, journalctl, C programs) through
//!
//!   /etc/localtime -> /userdata/leafkvm/localtime -> /usr/share/zoneinfo/<name>
//!
//! The first link is baked into the read-only rootfs (br-external overlay);
//! the second is rewritten here, so the setting survives A/B updates.
//! timedated cannot do this — it insists on writing /etc — hence no D-Bus.
//!
//! Rust-side consumers must not use `chrono::Local`: chrono decides whether
//! to re-read `/etc/localtime` from the mtime of that first-level symlink,
//! which never changes on a read-only root, so it would keep the zone from
//! process start. [`current`] is re-read from disk on every change instead
//! and is correct immediately. tz-rs is used for the TZif parsing (it
//! handles the POSIX footer, so no 2037 cliff and no dependence on
//! buildroot's `zic -b fat`); [`Zone`] adapts it to chrono's `TimeZone`
//! trait, which is what the `cron` crate wants.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use chrono::{
    Datelike as _, FixedOffset, MappedLocalTime, NaiveDate, NaiveDateTime, NaiveTime, Offset,
    TimeZone, Timelike as _,
};
use color_eyre::eyre;
use leafkvm_common::proto::{self, DeviceConfig};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::config;

const ZONEINFO_DIR: &str = "/usr/share/zoneinfo";
/// The name the unset state resolves to; also what systemd always accepts.
const UTC: &str = "UTC";

// ---- Zone: tz-rs behind chrono's TimeZone ----------------------------------

/// A resolved time zone.
#[derive(Clone)]
pub struct Zone(Arc<ZoneInner>);

struct ZoneInner {
    name: String,
    tz: tz::TimeZone,
}

impl Zone {
    pub fn utc() -> Self {
        Self::from_parts(UTC, tz::TimeZone::utc())
    }

    /// Resolve an IANA name against the on-board tzdata. The error is the
    /// reason, phrased for the client that sent the name.
    pub fn load(name: &str) -> Result<Self, String> {
        check_name_syntax(name)?;
        if name == UTC {
            // The fallback, valid even without tzdata (as in systemd).
            return Ok(Self::utc());
        }
        let path = Path::new(ZONEINFO_DIR).join(name);
        let meta = std::fs::metadata(&path).map_err(|e| format!("unknown timezone {name}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("unknown timezone {name}: not a zoneinfo file"));
        }
        let bytes =
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let tz = tz::TimeZone::from_tz_data(&bytes)
            .map_err(|e| format!("{} is not a valid TZif file: {e}", path.display()))?;
        Ok(Self::from_parts(name, tz))
    }

    fn from_parts(name: &str, tz: tz::TimeZone) -> Self {
        Self(Arc::new(ZoneInner {
            name: name.to_string(),
            tz,
        }))
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    fn offset(&self, ut_offset_secs: i32) -> ZoneOffset {
        ZoneOffset {
            zone: self.clone(),
            fixed: FixedOffset::east_opt(ut_offset_secs).unwrap_or(chrono::Utc.fix()),
        }
    }
}

impl PartialEq for Zone {
    fn eq(&self, other: &Self) -> bool {
        self.0.name == other.0.name
    }
}

impl fmt::Debug for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.name)
    }
}

/// The offset in force at one instant; carries its zone so chrono can get
/// back from a `DateTime<Zone>` to the `Zone`.
#[derive(Clone)]
pub struct ZoneOffset {
    zone: Zone,
    fixed: FixedOffset,
}

impl Offset for ZoneOffset {
    fn fix(&self) -> FixedOffset {
        self.fixed
    }
}

impl fmt::Debug for ZoneOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({})", self.zone.name(), self.fixed)
    }
}

impl fmt::Display for ZoneOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.fixed, f)
    }
}

impl TimeZone for Zone {
    type Offset = ZoneOffset;

    fn from_offset(offset: &ZoneOffset) -> Self {
        offset.zone.clone()
    }

    fn offset_from_local_date(&self, local: &NaiveDate) -> MappedLocalTime<ZoneOffset> {
        self.offset_from_local_datetime(&local.and_time(NaiveTime::MIN))
    }

    fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> MappedLocalTime<ZoneOffset> {
        let (d, t) = (local.date(), local.time());
        // chrono encodes a leap second as nanosecond >= 1e9; tz-rs rejects it.
        let found = tz::DateTime::find(
            d.year(),
            d.month() as u8,
            d.day() as u8,
            t.hour() as u8,
            t.minute() as u8,
            t.second() as u8,
            t.nanosecond().min(999_999_999),
            self.0.tz.as_ref(),
        );
        let Ok(found) = found else {
            return MappedLocalTime::None;
        };
        // Ascending by instant, so the first hit is chrono's "earliest".
        let mut hits = found.into_inner().into_iter().filter_map(|k| match k {
            tz::datetime::FoundDateTimeKind::Normal(dt) => {
                Some(self.offset(dt.local_time_type().ut_offset()))
            }
            tz::datetime::FoundDateTimeKind::Skipped { .. } => None,
        });
        match (hits.next(), hits.next()) {
            (None, _) => MappedLocalTime::None,
            (Some(only), None) => MappedLocalTime::Single(only),
            (Some(earliest), Some(latest)) => MappedLocalTime::Ambiguous(earliest, latest),
        }
    }

    fn offset_from_utc_date(&self, utc: &NaiveDate) -> ZoneOffset {
        self.offset_from_utc_datetime(&utc.and_time(NaiveTime::MIN))
    }

    fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> ZoneOffset {
        let secs = utc.and_utc().timestamp();
        // Err only outside tz-rs's representable range; UTC is as good an
        // answer as any there.
        let off = self
            .0
            .tz
            .find_local_time_type(secs)
            .map(|t| t.ut_offset())
            .unwrap_or(0);
        self.offset(off)
    }
}

/// The character rules systemd's `verify_timezone` applies (the name
/// becomes a path under zoneinfo and a symlink target, so this is what
/// keeps `..` and absolute paths out).
fn check_name_syntax(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("empty timezone name".into());
    }
    if name.len() >= 256 {
        return Err("timezone name too long".into());
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err(format!("invalid timezone name {name:?}"));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+' | b'/'))
    {
        return Err(format!("invalid timezone name {name:?}"));
    }
    Ok(())
}

/// set_property validation for `TimezoneConfig.timezone`.
pub fn validate(name: &str) -> Result<(), String> {
    Zone::load(name).map(|_| ())
}

// ---- The published zone -----------------------------------------------------

fn store() -> &'static watch::Sender<Zone> {
    static ZONE: OnceLock<watch::Sender<Zone>> = OnceLock::new();
    ZONE.get_or_init(|| watch::channel(Zone::utc()).0)
}

pub fn current() -> Zone {
    store().borrow().clone()
}

pub fn subscribe() -> watch::Receiver<Zone> {
    store().subscribe()
}

fn configured_name(config: &DeviceConfig) -> Option<String> {
    config
        .system
        .as_ref()
        .and_then(|s| s.timezone.as_ref())
        .and_then(|t| t.timezone.clone())
        .filter(|n| !n.is_empty())
}

fn apply(name: Option<&str>) {
    let zone = match name {
        None => Zone::utc(),
        Some(name) => Zone::load(name).unwrap_or_else(|e| {
            warn!("configured timezone rejected, using UTC: {e}");
            Zone::utc()
        }),
    };
    if let Err(e) = write_localtime_link(zone.name()) {
        warn!(
            "cannot point {} at the {} zone, the OS keeps its old zone: {e}",
            config::localtime_link_path().display(),
            zone.name()
        );
    }
    let changed = store().send_if_modified(|cur| {
        if *cur == zone {
            return false;
        }
        *cur = zone;
        true
    });
    if changed {
        info!("device timezone is now {}", current().name());
    }
}

/// Repoint the userdata half of the `/etc/localtime` chain. Atomic
/// (symlink to a temp name, then rename), like timedated does it.
fn write_localtime_link(name: &str) -> std::io::Result<()> {
    let link = config::localtime_link_path();
    let target = PathBuf::from(ZONEINFO_DIR).join(name);
    if std::fs::read_link(&link).ok().as_deref() == Some(target.as_path()) {
        return Ok(());
    }
    let tmp = link.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(&target, &tmp)?;
    if let Err(e) = std::fs::rename(&tmp, &link) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    debug!("{} -> {}", link.display(), target.display());
    Ok(())
}

/// Resolve and apply the configured zone. Synchronous, for startup: the
/// consumers spawned afterwards then never see the UTC placeholder.
pub fn init() {
    apply(configured_name(&config::read()).as_deref());
}

/// Supervised task: re-apply whenever the configured name changes.
pub async fn run(shutdown: CancellationToken) -> eyre::Result<()> {
    let mut cfg_rx = config::subscribe();
    let mut last = configured_name(&cfg_rx.borrow_and_update());
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            changed = cfg_rx.changed() => {
                if changed.is_err() {
                    std::future::pending::<()>().await; // store is static; unreachable
                }
                let name = configured_name(&cfg_rx.borrow_and_update());
                if name != last {
                    last = name;
                    apply(last.as_deref());
                }
            }
        }
    }
}

// ---- The zone list ------------------------------------------------------------

/// Every zone a person may pick: the zones of zone1970.tab (the
/// canonical, currently inhabited ones) plus UTC, sorted by name, each
/// with its countries, tzdata's comment and its aliases. Static per
/// firmware build, like the tzdata it comes from. Aliases such as
/// `Asia/Calcutta` are not entries of their own but are accepted by
/// [`validate`], since browsers still report some of them.
pub fn list() -> &'static [proto::TimezoneInfo] {
    static LIST: OnceLock<Vec<proto::TimezoneInfo>> = OnceLock::new();
    LIST.get_or_init(|| {
        let dir = Path::new(ZONEINFO_DIR);
        let tab = std::fs::read_to_string(dir.join("zone1970.tab")).unwrap_or_else(|e| {
            warn!("cannot read zone1970.tab: {e}");
            String::new()
        });
        let mut files = Vec::new();
        zoneinfo_files(dir, "", &mut files);
        build_list(&tab, files)
    })
}

/// Every TZif file under `dir` as (name, contents), skipping the `posix/`
/// and `right/` trees (duplicates of the whole database).
fn zoneinfo_files(dir: &Path, prefix: &str, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(file_name) = entry.file_name().into_string() else { continue };
        let name = format!("{prefix}{file_name}");
        let path = entry.path();
        // metadata() follows symlinks: a linked zone is a file like any other.
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            if name != "posix" && name != "right" {
                zoneinfo_files(&path, &format!("{name}/"), out);
            }
        } else if let Ok(bytes) = std::fs::read(&path) {
            if bytes.starts_with(b"TZif") {
                out.push((name, bytes));
            }
        }
    }
}

/// The list from zone1970.tab's text and the zoneinfo files. An alias is
/// any other file with byte-identical data: tzdata turns zones that agree
/// since 1970 into links, so equal data means the same zone however the
/// build installed the links (hard, symbolic, or copies).
fn build_list(zone1970: &str, files: Vec<(String, Vec<u8>)>) -> Vec<proto::TimezoneInfo> {
    let mut zones: Vec<proto::TimezoneInfo> = zone1970
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut cols = l.split('\t');
            let countries = cols.next()?;
            let name = cols.nth(1)?;
            Some(proto::TimezoneInfo {
                name: name.to_string(),
                countries: countries.split(',').map(str::to_string).collect(),
                comment: cols.next().unwrap_or_default().to_string(),
                aliases: Vec::new(),
            })
        })
        .collect();
    zones.push(proto::TimezoneInfo {
        name: UTC.to_string(),
        ..Default::default()
    });
    zones.sort_by(|a, b| a.name.cmp(&b.name));
    zones.dedup_by(|a, b| a.name == b.name);

    let index: HashMap<&str, usize> = zones
        .iter()
        .enumerate()
        .map(|(i, z)| (z.name.as_str(), i))
        .collect();
    let mut by_data: HashMap<&[u8], usize> = HashMap::new();
    for (name, bytes) in &files {
        if let Some(&i) = index.get(name.as_str()) {
            by_data.insert(bytes, i);
        }
    }
    let mut aliases: Vec<(usize, String)> = files
        .iter()
        .filter(|(name, _)| !index.contains_key(name.as_str()))
        .filter_map(|(name, bytes)| Some((*by_data.get(bytes.as_slice())?, name.clone())))
        .collect();
    aliases.sort();
    for (i, name) in aliases {
        zones[i].aliases.push(name);
    }
    zones
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Central European Time as a POSIX rule: no zoneinfo files needed.
    fn cet() -> Zone {
        Zone::from_parts(
            "Test/CET",
            tz::TimeZone::from_posix_tz("CET-1CEST,M3.5.0,M10.5.0/3").unwrap(),
        )
    }

    fn naive(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn local_to_utc_handles_gap_and_overlap() {
        let z = cet();
        let MappedLocalTime::Single(o) =
            z.offset_from_local_datetime(&naive("2026-06-01 09:00:00"))
        else {
            panic!("expected a unique mapping");
        };
        assert_eq!(o.fix().local_minus_utc(), 7200);
        // Spring forward 2026-03-29 02:00 -> 03:00: 02:30 does not exist.
        assert!(matches!(
            z.offset_from_local_datetime(&naive("2026-03-29 02:30:00")),
            MappedLocalTime::None
        ));
        // Fall back 2026-10-25 03:00 -> 02:00: 02:30 happens twice, DST first.
        let MappedLocalTime::Ambiguous(a, b) =
            z.offset_from_local_datetime(&naive("2026-10-25 02:30:00"))
        else {
            panic!("expected an ambiguous mapping");
        };
        assert_eq!(
            (a.fix().local_minus_utc(), b.fix().local_minus_utc()),
            (7200, 3600)
        );
    }
}
