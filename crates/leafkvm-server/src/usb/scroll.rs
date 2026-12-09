// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Enhanced wheel/AC Pan conversion and host-selected resolution on the absolute
//! interface, plus traditional vertical scrolling on the boot relative mouse.
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::AsRawFd as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::unix::AsyncFd;
use tokio_util::sync::CancellationToken;
use tracing::warn;

pub(super) const FEATURE_ID: u8 = 3;
pub(super) const COUNTS_PER_NOTCH: u8 = 12;
pub(super) const PHYSICAL_MIN: i8 = -117;
pub(super) const PHYSICAL_MAX: i8 = 118;
const MAX_REPORT: i32 = 6;
/// Twice the full-speed endpoint interval (configfs `HID_INTERVAL`), so the
/// host has polled each wheel report before the next one is written.
const REPORT_SPACING: std::time::Duration = std::time::Duration::from_millis(8);

// AxisRay's physical range yields macOS resolution 108 (12 * default 9)
// while Windows' integer physical scaling preserves every emitted count.
const _: () = {
    assert!(25400 / (PHYSICAL_MAX as i32 - PHYSICAL_MIN as i32) == 9 * COUNTS_PER_NOTCH as i32);
    let mut v = -MAX_REPORT;
    while v <= MAX_REPORT {
        assert!(PHYSICAL_MIN as i32 + (v + 127) * 235 / 254 == v);
        v += 1;
    }
};

#[derive(Default)]
struct Source {
    high_precision: bool,
    remainder: [f64; 2],
}

/// Boot relative mouse report (buttons, relative X/Y, whole-notch wheel).
/// Movement and scroll share the button state and write lock.
pub(super) struct RelativeMouse {
    file: Arc<File>,
    state: Mutex<RelativeState>,
}

#[derive(Default)]
struct RelativeState {
    buttons: u8,
    sources: HashMap<u64, Source>,
}

impl RelativeMouse {
    pub(super) fn new(file: Arc<File>) -> Arc<Self> {
        Arc::new(Self {
            file,
            state: Mutex::new(RelativeState::default()),
        })
    }

    pub(super) fn write_movement(&self, dx: i32, dy: i32, buttons: u8) {
        let mut state = self.state.lock().unwrap();
        state.buttons = buttons;
        super::write_report(
            Some(&self.file),
            "relative mouse",
            &[buttons, dx as u8, dy as u8, 0],
        );
    }

    pub(super) fn write_scroll(&self, source: u64, y: f64) {
        let mut state = self.state.lock().unwrap();
        let counts = state
            .sources
            .entry(source)
            .or_default()
            .convert(0.0, y, false, 1)[1];
        if counts != 0 {
            super::write_report(
                Some(&self.file),
                "relative wheel",
                &[state.buttons, 0, 0, counts as i8 as u8],
            );
        }
    }

    pub(super) fn forget_source(&self, source: u64) {
        self.state.lock().unwrap().sources.remove(&source);
    }
}

impl Source {
    fn convert(&mut self, x: f64, y: f64, high_precision: bool, resolution: u8) -> [i32; 2] {
        if self.high_precision != high_precision {
            self.remainder = [0.0; 2];
            self.high_precision = high_precision;
        }
        let mut result = [0; 2];
        for (axis, notches) in [x, y].into_iter().enumerate() {
            if !notches.is_finite() {
                continue;
            }
            // Bound work from untrusted input.
            let notches = notches.clamp(-127.0, 127.0);
            let whole = notches.trunc();
            // Whole notches bypass fractional carry: an opposite-direction
            // residue must not turn a mouse notch into eleven counts.
            let fractional = (notches - whole) * f64::from(resolution) + self.remainder[axis];
            let rounded = fractional.round();
            let counts = if (fractional - rounded).abs() < 1e-9 {
                rounded
            } else {
                fractional.trunc()
            };
            self.remainder[axis] = fractional - counts;
            result[axis] = (whole * f64::from(resolution) + counts) as i32;
        }
        result
    }
}

struct State {
    resolution: u8,
    sources: HashMap<u64, Source>,
    /// Converted counts not yet reported, X then Y. See [`ScrollDevice::pace_reports`].
    pending: [i32; 2],
}

impl Default for State {
    fn default() -> Self {
        // macOS does not negotiate the multiplier; it uses the physical range.
        Self {
            resolution: COUNTS_PER_NOTCH,
            sources: HashMap::new(),
            pending: [0; 2],
        }
    }
}

impl State {
    fn set_feature(&mut self, value: u8) -> bool {
        let resolution = match value & 3 {
            0 => 1,
            1 => COUNTS_PER_NOTCH,
            _ => return false, // outside the descriptor's logical range
        };
        if resolution != self.resolution {
            self.resolution = resolution;
            self.sources.clear();
        }
        true
    }
}

pub(super) struct ScrollDevice {
    file: Arc<File>,
    state: Mutex<State>,
    /// Wakes [`ScrollDevice::pace_reports`] when counts become pending.
    wake: tokio::sync::Notify,
}

impl ScrollDevice {
    pub(super) fn new(file: Arc<File>) -> io::Result<Arc<Self>> {
        let device = Arc::new(Self {
            file,
            state: Mutex::new(State::default()),
            wake: tokio::sync::Notify::new(),
        });
        device.publish_feature(COUNTS_PER_NOTCH)?;
        // GET_REPORT must never replay relative scroll movement.
        cache_report(&device.file, &[2, 0, 0])?;
        Ok(device)
    }

    fn publish_feature(&self, resolution: u8) -> io::Result<()> {
        cache_report(
            &self.file,
            &[FEATURE_ID, u8::from(resolution == COUNTS_PER_NOTCH)],
        )
    }

    pub(super) fn write(&self, source: u64, x: f64, y: f64, high_precision: bool) {
        let mut state = self.state.lock().unwrap();
        let resolution = state.resolution;
        let counts =
            state
                .sources
                .entry(source)
                .or_default()
                .convert(x, y, high_precision, resolution);
        state.pending[0] += counts[0];
        state.pending[1] += counts[1];
        drop(state);
        self.wake.notify_one();
    }

    /// Reports pending counts one report per [`REPORT_SPACING`].
    ///
    /// The endpoint runs in overwrite mode: it holds one unsent report and
    /// a new write replaces it. Absolute reports lose nothing that way, but
    /// wheel reports carry deltas, and one notch is two reports at most
    /// [`MAX_REPORT`] counts each — written back to back, a burst reached the
    /// host as its last report or two (a 5-notch macro scroll moved the
    /// page about one notch). Spacing reports beyond the polling interval
    /// delivers every count; small browser wheel events still go out at
    /// once, as a single report.
    pub(super) async fn pace_reports(self: Arc<Self>, cancel: CancellationToken) {
        cancel
            .run_until_cancelled(async {
                loop {
                    self.wake.notified().await;
                    loop {
                        let report = {
                            let mut state = self.state.lock().unwrap();
                            let report = reports(state.pending).next();
                            if let Some([_, dy, dx]) = report {
                                state.pending[0] -= i32::from(dx as i8);
                                state.pending[1] -= i32::from(dy as i8);
                            }
                            report
                        };
                        let Some(report) = report else { break };
                        super::write_report(Some(&self.file), "wheel", &report);
                        tokio::time::sleep(REPORT_SPACING).await;
                    }
                }
            })
            .await;
    }

    pub(super) fn forget_source(&self, source: u64) {
        self.state.lock().unwrap().sources.remove(&source);
    }

    fn reset(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        *state = State::default();
        self.publish_feature(state.resolution)
    }

    pub(super) async fn read_features(self: Arc<Self>, cancel: CancellationToken) {
        let file = match self.file.try_clone().and_then(AsyncFd::new) {
            Ok(file) => file,
            Err(e) => {
                warn!("cannot read mouse feature reports: {e}");
                return;
            }
        };
        cancel
            .run_until_cancelled(async {
                let mut buf = [0u8; 64];
                loop {
                    let mut guard = match file.readable().await {
                        Ok(guard) => guard,
                        Err(e) => {
                            warn!("mouse feature readiness failed: {e}");
                            return;
                        }
                    };
                    match guard.try_io(|inner| inner.get_ref().read(&mut buf)) {
                        Ok(Ok(0)) => {
                            if let Err(e) = self.reset() {
                                warn!("resetting mouse resolution: {e}");
                            }
                            drop(guard);
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        Ok(Ok(n)) => {
                            if let [FEATURE_ID, value] = &buf[..n] {
                                let mut state = self.state.lock().unwrap();
                                if state.set_feature(*value) {
                                    if let Err(e) = self.publish_feature(state.resolution) {
                                        warn!("publishing mouse resolution: {e}");
                                    }
                                }
                            }
                        }
                        Ok(Err(e))
                            if matches!(e.raw_os_error(), Some(libc::ESHUTDOWN | libc::ENOMEM)) =>
                        {
                            // This tree's f_hidg_ssreport_read returns ENOMEM when
                            // disabled with no SET_REPORT buffer; newer variants
                            // may use ESHUTDOWN. Neither ends the reader's lifetime.
                            // The next host may be macOS: never retain the previous
                            // host's low-resolution request across a disconnect.
                            if let Err(e) = self.reset() {
                                warn!("resetting mouse resolution: {e}");
                            }
                            drop(guard);
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                        Ok(Err(e)) => {
                            warn!("reading mouse feature report: {e}");
                            return;
                        }
                        Err(_) => {}
                    }
                }
            })
            .await;
    }
}

fn reports([mut x, mut y]: [i32; 2]) -> impl Iterator<Item = [u8; 3]> {
    std::iter::from_fn(move || {
        if x == 0 && y == 0 {
            return None;
        }
        let dx = x.clamp(-MAX_REPORT, MAX_REPORT);
        let dy = y.clamp(-MAX_REPORT, MAX_REPORT);
        x -= dx;
        y -= dy;
        Some([2, dy as i8 as u8, dx as i8 as u8])
    })
}

// linux/usb/g_hid.h; fixed-width layout is identical on 32- and 64-bit hosts.
#[repr(C)]
struct CachedReport {
    id: u8,
    userspace_req: u8,
    length: u16,
    data: [u8; 64],
    padding: [u8; 4],
}

const _: () = assert!(size_of::<CachedReport>() == 72);

fn cache_report(file: &File, data: &[u8]) -> io::Result<()> {
    let mut report = CachedReport {
        id: data[0],
        userspace_req: 0,
        length: data.len() as u16,
        data: [0; 64],
        padding: [0; 4],
    };
    report.data[..data.len()].copy_from_slice(data);
    const REQUEST: libc::c_ulong = (1 << 30)
        | ((size_of::<CachedReport>() as libc::c_ulong) << 16)
        | (b'g' as libc::c_ulong) << 8
        | 0x42;
    // SAFETY: the ioctl copies this initialized, correctly sized UAPI structure.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), REQUEST, &report) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_resolution_and_mode_changes() {
        let mut source = Source::default();
        assert_eq!(source.convert(0.0, 0.75, true, 1), [0, 0]);
        assert_eq!(source.convert(0.0, 0.25, true, 1), [0, 1]);
        source.convert(0.0, -0.75, true, 1);
        assert_eq!(source.convert(0.0, 1.0, false, 1), [0, 1]);
        assert_eq!(source.remainder, [0.0, 0.0]);
    }

    #[test]
    fn whole_notch_bypasses_opposite_remainder() {
        let mut source = Source::default();
        source.convert(0.0, -0.01, true, 12);
        assert_eq!(source.convert(0.0, 1.0, true, 12), [0, 12]);
        assert!((source.remainder[1] + 0.12).abs() < 1e-9);
    }

    #[test]
    fn arbitrary_partitions_conserve_signed_movement() {
        for resolution in [1, 12] {
            let mut source = Source::default();
            let (mut input, mut output) = (0.0, 0);
            for i in 0..10000 {
                let delta = ((i * 7919 % 2001) as f64 - 1000.0) / 10000.0;
                input += delta * f64::from(resolution);
                output += source.convert(0.0, delta, true, resolution)[1];
                assert!((input - f64::from(output) - source.remainder[1]).abs() < 1e-8);
                assert!(source.remainder[1].abs() < 1.0);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn paced_reports_deliver_every_count() {
        let path = std::env::temp_dir().join(format!("leafkvm-wheel-test-{}", std::process::id()));
        let file = Arc::new(File::create(&path).unwrap());
        let device = Arc::new(ScrollDevice {
            file,
            state: Mutex::new(State::default()),
            wake: tokio::sync::Notify::new(),
        });
        let cancel = CancellationToken::new();
        let pacer = tokio::spawn(device.clone().pace_reports(cancel.clone()));
        // Five macro notches, then a fractional browser delta while the
        // first burst is still being paced.
        device.write(1, 0.0, 5.0, false);
        tokio::time::sleep(REPORT_SPACING).await;
        device.write(2, -1.5, 0.25, true);
        tokio::time::sleep(REPORT_SPACING * 20).await;
        cancel.cancel();
        pacer.await.unwrap();

        let written = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let mut sum = [0, 0];
        for report in written.chunks(3) {
            let [id, y, x] = report else { panic!("partial report") };
            assert_eq!(*id, 2);
            sum[0] += i32::from(*x as i8);
            sum[1] += i32::from(*y as i8);
        }
        // One report carries both axes: 63 counts of Y need 11.
        assert_eq!(written.len() / 3, 11);
        assert_eq!(sum, [-18, 5 * 12 + 3]);
        assert_eq!(device.state.lock().unwrap().pending, [0, 0]);
    }

    #[test]
    fn splitting_preserves_totals_and_windows_scaling() {
        for counts in [[12, -12], [1524, -1524], [-3, 17], [0, 0]] {
            let mut sum = [0, 0];
            for [id, y, x] in reports(counts) {
                assert_eq!(id, 2);
                for (axis, value) in [x as i8 as i32, y as i8 as i32].into_iter().enumerate() {
                    assert!(value.abs() <= 6);
                    assert_eq!(-117 + (value + 127) * 235 / 254, value);
                    sum[axis] += value;
                }
            }
            assert_eq!(sum, counts);
        }
    }
}
