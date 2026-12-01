// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Undoing HDMI pixel repetition: the capture source's shrink stage for a
//! bridge report with `pixel_repetition` N > 1.
//!
//! With pixel repetition every source pixel is on the wire N times (the AVI
//! InfoFrame says how often), so the receiver captures a picture N times as
//! wide as the source's. The VGA adapter sends this for sources whose pixel
//! clock is too low for HDMI: its ADC then samples each source pixel N times.
//! This stage scales the capture to 1/N of the width with the RGA, into its
//! own buffers, and the consumers (encoder, preview, screenshot) see a
//! source of the native width.
//!
//! The shrink follows the capture row by row, so the consumers keep the
//! progressive input (rolling encoding): at the first record of a frame the
//! stage picks an output buffer for it (none free: that frame is dropped),
//! and every record shrinks only the rows that arrived since the previous
//! one (a band, about 64 rows; see `PROGRESS_STEP` in `source.rs`) into
//! that buffer, synchronously on the capture task. The capture source then
//! delivers the record as usual, with the output buffer and its shrunk rows
//! in place of the capture buffer (see [`Repeat::translate`]).
//!
//! The RGA's default integer downscale averages each group of N samples
//! (unlike its "linear" mode, which averages only the first two), which is
//! robust to VGA ADC phase edge samples. Because scaling is horizontal-only,
//! band-by-band shrinking is byte-identical to whole-frame shrinking.
//!
//! Semi-planar formats (NV16, NV12; not seen from the VGA adapter, which
//! sends RGB) shrink in bands of even rows, so a 4:2:0 band covers whole
//! chroma rows; the RGA takes no odd height of them at all.
//!
//! Without repetition none of this exists: the capture source delivers its
//! own buffers as before (see `source.rs`).

use std::cell::Cell;
use std::os::fd::AsRawFd as _;

use color_eyre::eyre;
use leafkvm_common::pixel_format::PixelFormat;
use leafkvm_vicap::{Format, Record, RecordKind};
use rk_dma_buf_mem::DmaBuffer;
use rk_rga::{ImRect, RgaBuffer};
use tracing::debug;

use super::source::SourceParams;

/// Output buffers in rotation; as many as the capture has, so a consumer
/// reading without a hold (the GUI preview) gets as long as before.
const BUFFERS: usize = 5;

/// Hold indices of the output buffers start here (capture buffers are
/// below), so the capture source tells their releases apart.
pub(super) const INDEX_BASE: u32 = 1 << 16;

pub(super) struct OutSlot {
    /// Imported into the RGA once; declared before `buf`, so the handle is
    /// released before the buffer.
    rga: RgaBuffer,
    pub buf: DmaBuffer,
    pub holds: Cell<u32>,
    /// A frame is being shrunk into it.
    filling: bool,
}

/// The frame in one capture buffer, as this stage follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fill {
    /// No frame started.
    Idle,
    /// Every output buffer was held at the frame's first record: its
    /// records are not delivered.
    Skip,
    /// Shrinking into output buffer `out`, whose first `rows` rows are done.
    Into { out: usize, rows: u32 },
}

/// The RGA's view of a picture: format, size and stride in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    format: rk_rga::Format,
    width: u32,
    height: u32,
    /// Pixels per row of the luma (or only) plane; a semi-planar chroma
    /// plane follows the luma plane directly.
    wstride: u32,
}

impl Layout {
    fn import(&self, fd: i32, size: usize) -> eyre::Result<RgaBuffer> {
        Ok(RgaBuffer::from_fd(
            fd,
            size,
            self.width,
            self.height,
            self.format,
            self.wstride,
            self.height,
        )?)
    }

    fn band(&self, y0: u32, y1: u32) -> ImRect {
        ImRect {
            x: 0,
            y: y0,
            width: self.width,
            height: y1 - y0,
        }
    }
}

/// The RGA format of a capture format and its bytes per pixel in the
/// stride (the luma plane's for semi-planar ones). Packed YUV 4:4:4 has no
/// RGA format; it scales as three independent channels, like RGB.
fn rga_format(format: PixelFormat) -> eyre::Result<(rk_rga::Format, u32)> {
    Ok(match format {
        PixelFormat::YUV444 => (rk_rga::Format::RK_FORMAT_RGB_888, 3),
        PixelFormat::RGB888 => (format.try_into()?, 3),
        PixelFormat::NV16 | PixelFormat::NV12 => (format.try_into()?, 1),
        other => return Err(eyre::eyre!("pixel repetition of a {other} capture")),
    })
}

/// The wire picture and the native one for `n`-fold repetition of a capture
/// of `format` at `width` x `height` with `stride` bytes per row: the
/// native width is 1/n (even for semi-planar formats, whose chroma pairs
/// cover two pixels), its stride the capture driver's default (width
/// aligned to 128 pixels). Also the native buffer size.
fn layouts(
    format: PixelFormat,
    width: u32,
    height: u32,
    stride: u32,
    n: u32,
) -> eyre::Result<(Layout, Layout, u32)> {
    let (rga, bpp) = rga_format(format)?;
    let mut native = width / n;
    // Luma rows plus the chroma plane: as tall for NV16, half for NV12.
    let rows = match format {
        // The RGA takes no odd height of a YUV picture.
        PixelFormat::NV16 => {
            native &= !1;
            eyre::ensure!(height % 2 == 0, "odd NV16 height {height}");
            2 * height
        }
        PixelFormat::NV12 => {
            native &= !1;
            eyre::ensure!(height % 2 == 0, "odd NV12 height {height}");
            height + height / 2
        }
        _ => height,
    };
    eyre::ensure!(native > 0 && height > 0, "empty native picture");
    let wstride = native.div_ceil(128) * 128;
    let wire = Layout {
        format: rga,
        width,
        height,
        wstride: stride / bpp,
    };
    let out = Layout {
        format: rga,
        width: native,
        height,
        wstride,
    };
    Ok((wire, out, wstride * bpp * rows))
}

pub(super) struct Repeat {
    wire: Layout,
    out: Layout,
    /// Semi-planar: bands of even rows.
    even: bool,
    slots: Vec<OutSlot>,
    /// The capture buffers, imported on first use (by capture index).
    sources: Vec<Option<RgaBuffer>>,
    /// The frame in flight per capture buffer (by capture index).
    fills: Vec<Fill>,
    next: usize,
    params: SourceParams,
}

impl Repeat {
    /// The shrink of `n`-fold repetition for the capture `format` (as the
    /// receiver set it up), with `wire` the session's parameters at the
    /// wire size.
    pub fn new(format: &Format, wire: &SourceParams, n: u32) -> eyre::Result<Repeat> {
        eyre::ensure!((2..=10).contains(&n), "pixel repetition {n}");
        let (wire_layout, out, size) =
            layouts(wire.format, format.width, format.height, format.stride, n)?;
        let mut slots = Vec::with_capacity(BUFFERS);
        for _ in 0..BUFFERS {
            let buf = DmaBuffer::new(size as usize)
                .map_err(|e| eyre::eyre!("pixel repetition buffer allocation: {e}"))?;
            slots.push(OutSlot {
                rga: out.import(buf.as_raw_fd(), buf.size())?,
                buf,
                holds: Cell::new(0),
                filling: false,
            });
        }
        let bpp = rga_format(wire.format)?.1;
        Ok(Repeat {
            wire: wire_layout,
            out,
            even: matches!(wire.format, PixelFormat::NV16 | PixelFormat::NV12),
            slots,
            sources: Vec::new(),
            fills: Vec::new(),
            next: 0,
            params: SourceParams {
                width: out.width,
                stride: out.wstride * bpp,
                ..*wire
            },
        })
    }

    pub fn params(&self) -> &SourceParams {
        &self.params
    }

    pub fn slot(&self, index: usize) -> &OutSlot {
        &self.slots[index]
    }

    /// A consumer released a hold taken with index [`INDEX_BASE`] + i.
    pub fn release(&self, index: u32) {
        if let Some(slot) = index
            .checked_sub(INDEX_BASE)
            .and_then(|i| self.slots.get(i as usize))
        {
            slot.holds.set(slot.holds.get().saturating_sub(1));
        }
    }

    /// Follow record `r` of capture buffer `index` (`input`, which outlives
    /// this stage): at a frame's first record pick an output buffer, then
    /// shrink the rows that arrived since the last record into it. The
    /// output buffer and its rows ready to deliver the record with, or
    /// None if the frame is dropped (every output buffer was held when it
    /// started).
    pub fn translate(
        &mut self,
        index: usize,
        input: &DmaBuffer,
        r: &Record,
    ) -> eyre::Result<Option<(usize, u32)>> {
        if self.fills.len() <= index {
            self.fills.resize(index + 1, Fill::Idle);
            self.sources.resize_with(index + 1, || None);
        }
        if self.fills[index] == Fill::Idle {
            self.fills[index] = match self.free() {
                Some(out) => {
                    self.slots[out].filling = true;
                    Fill::Into { out, rows: 0 }
                }
                None => Fill::Skip,
            };
        }
        let terminal = r.is_terminal();
        let Fill::Into { out, rows } = self.fills[index] else {
            if terminal {
                self.fills[index] = Fill::Idle;
                debug!(
                    "pixel repetition: every output buffer was held, frame {} dropped",
                    r.sequence
                );
            }
            return Ok(None);
        };
        let height = self.out.height;
        let ready = match r.kind() {
            RecordKind::Capturing if self.even => r.rows.min(height) & !1,
            RecordKind::Capturing => r.rows.min(height),
            RecordKind::Done => height,
            RecordKind::Aborted | RecordKind::Unknown(_) => rows,
        };
        if terminal {
            self.fills[index] = Fill::Idle;
            self.slots[out].filling = false;
        } else {
            self.fills[index] = Fill::Into {
                out,
                rows: ready.max(rows),
            };
        }
        if ready > rows {
            let source = match &mut self.sources[index] {
                Some(source) => source,
                empty => empty.insert(self.wire.import(input.as_raw_fd(), input.size())?),
            };
            // Synchronous: the rows are in the output when it returns.
            rk_rga::improcess(
                source,
                &mut self.slots[out].rga,
                None,
                Some(self.wire.band(rows, ready)),
                Some(self.out.band(rows, ready)),
                None,
                Default::default(),
            )?;
        }
        Ok(Some((out, ready.max(rows))))
    }

    fn free(&mut self) -> Option<usize> {
        for k in 0..BUFFERS {
            let i = (self.next + k) % BUFFERS;
            let slot = &self.slots[i];
            if slot.holds.get() == 0 && !slot.filling {
                self.next = (i + 1) % BUFFERS;
                return Some(i);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_layouts() {
        // 320x240 x4 RGB: capture 1280 wide, stride 1280 * 3.
        let (wire, out, size) = layouts(PixelFormat::RGB888, 1280, 240, 3840, 4).unwrap();
        assert_eq!((wire.width, wire.wstride), (1280, 1280));
        assert_eq!((out.width, out.height, out.wstride), (320, 240, 384));
        assert_eq!(size, 384 * 3 * 240);
        // 720x400 x2 YUV 4:4:4 scales as RGB_888.
        let (wire, out, _) = layouts(PixelFormat::YUV444, 1440, 400, 4608, 2).unwrap();
        assert_eq!(wire.format, rk_rga::Format::RK_FORMAT_RGB_888);
        assert_eq!((out.width, out.wstride), (720, 768));
        // Semi-planar: even native width, chroma plane rows in the size.
        let (_, out, size) = layouts(PixelFormat::NV16, 1440, 480, 1536, 3).unwrap();
        assert_eq!((out.width, out.wstride), (480, 512));
        assert_eq!(size, 512 * 480 * 2);
        let (_, out, size) = layouts(PixelFormat::NV12, 1366, 768, 1408, 2).unwrap();
        assert_eq!(out.width, 682);
        assert_eq!(size, 768 * (768 + 384));
        assert!(layouts(PixelFormat::NV12, 1440, 481, 1536, 2).is_err());
        assert!(layouts(PixelFormat::NV16, 1440, 481, 1536, 2).is_err());
        assert!(layouts(PixelFormat::RGB888, 3, 480, 384, 4).is_err());
    }
}
