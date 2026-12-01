// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! RV1126B MIPI CSI-2 receiver through the LeafKVM `rk-vicap` driver
//! (`/dev/vicap`: D-PHY, CSI-2 host and VICAP).
//!
//! The contract is the kernel UAPI header `include/uapi/linux/rk-vicap.h`;
//! the structures here mirror it field for field. In short:
//!
//! * The receiver does not know the transmitter: what the HDMI bridge sends
//!   (size, CSI-2 data type, lane rate) comes from the bridge (D-Bus), and
//!   the receiver must be started before the bridge streams.
//! * [`Vicap::caps`] says what the receiver takes, [`Vicap::set_format`] sets
//!   the link and picks the memory layout and the mode (whole-frame or
//!   progressive), then dma-bufs are registered ([`Vicap::add_buffer`]),
//!   queued, and the stream started.
//! * [`Vicap::read_records`] returns [`Record`]s: per buffer the latest state
//!   (`Capturing { rows }`, `Done`, `Aborted`). A buffer comes back to userspace when the
//!   read of its `Done`/`Aborted` record returns; it is never written after
//!   that until it is queued again.
//! * Once a `Capturing` record of a frame was read, the frame is guaranteed to
//!   end in a `Done` or `Aborted` record. A failed frame nobody saw is requeued
//!   silently.
//! * A transmitter that sends something else than the format only produces
//!   `Aborted` frames (size error, timeout) or none; the capture never writes
//!   outside a buffer's configured frame.

use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

pub const DEVICE: &str = "/dev/vicap";
/// Buffer slots (`VICAP_MAX_BUFFERS`).
pub const MAX_BUFFERS: u32 = 16;

/// Format table entries (`VICAP_MAX_FORMATS`).
pub const MAX_FORMATS: usize = 16;

/// CSI-2 data types the receiver takes (`VICAP_DT_*`).
pub mod dt {
    /// Legacy YCbCr 4:2:0 8-bit.
    pub const YUV420_8_LEGACY: u32 = 0x1a;
    /// YCbCr 4:2:2 8-bit.
    pub const YUV422_8: u32 = 0x1e;
    /// RGB888, also YCbCr 4:4:4 carried as RGB888.
    pub const RGB888: u32 = 0x24;
}

/// `V4L2_PIX_FMT_*` memory formats [`Vicap::set_format`] takes.
pub mod fourcc {
    const fn f(c: &[u8; 4]) -> u32 {
        u32::from_le_bytes(*c)
    }
    /// Bytes B,G,R (RGB888 carrier).
    pub const BGR24: u32 = f(b"BGR3");
    /// Bytes R,G,B (RGB888 carrier).
    pub const RGB24: u32 = f(b"RGB3");
    /// Bytes Y,U,V (RGB888 carrier with YCbCr 4:4:4 content).
    pub const YUV24: u32 = f(b"YUV3");
    /// From YUV422 (chroma averaged over row pairs) or legacy YUV420.
    pub const NV12: u32 = f(b"NV12");
    pub const NV21: u32 = f(b"NV21");
    /// From YUV422.
    pub const NV16: u32 = f(b"NV16");
    pub const NV61: u32 = f(b"NV61");

    /// The four characters, for logs.
    pub fn name(fourcc: u32) -> String {
        String::from_utf8_lossy(&fourcc.to_le_bytes()).into_owned()
    }
}

/// Record flags (`VICAP_F_*`): why a frame was aborted, warnings on a done
/// frame.
pub mod flags {
    /// The frame size differed from the format.
    pub const SIZE_ERR: u32 = 1 << 0;
    /// Receiver or DMA FIFO overflow.
    pub const OVERFLOW: u32 = 1 << 1;
    /// AXI bus error.
    pub const BUS_ERR: u32 = 1 << 2;
    /// No frame end in time (signal lost?).
    pub const TIMEOUT: u32 = 1 << 3;
    /// Interrupts out of order, resynchronised.
    pub const SEQ_ERR: u32 = 1 << 4;
    /// Done frame: DDR bandwidth warning.
    pub const BW_LACK: u32 = 1 << 6;
    /// Done frame: CSI-2 packet error (CRC, ECC, sync) during the frame.
    pub const LINK_ERR: u32 = 1 << 7;
}

/// A memory format and the data type it takes (`struct vicap_format_desc`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FormatDesc {
    pub fourcc: u32,
    pub data_type: u32,
}

/// What the receiver supports (`struct vicap_caps`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// Data lanes wired to the transmitter.
    pub lanes: u32,
    pub num_formats: u32,
    /// D-PHY lane rate range, bit/s per lane.
    pub max_lane_rate: u64,
    pub min_lane_rate: u64,
    pub formats: [FormatDesc; MAX_FORMATS],
    pub reserved: [u32; 6],
}

impl Caps {
    pub fn formats(&self) -> &[FormatDesc] {
        &self.formats[..(self.num_formats as usize).min(MAX_FORMATS)]
    }

    /// The receiver takes `fourcc` from a stream of `data_type`.
    pub fn supports(&self, fourcc: u32, data_type: u32) -> bool {
        self.formats()
            .iter()
            .any(|f| f.fourcc == fourcc && f.data_type == data_type)
    }
}

/// Link, memory layout and mode (`struct vicap_format`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    /// Frame size, as the transmitter sends it, any from 1 to 8192. Rows are
    /// written rounded up to 4 pixels (zero after the source's), which the
    /// stride must hold (the default stride does). With the YUV422_8 data
    /// type a width of 4n + 2 also loses its last 2 pixels (zero), and with
    /// NV12 the last row of an odd height gets no chroma.
    pub width: u32,
    pub height: u32,
    /// [`fourcc`] memory format.
    pub fourcc: u32,
    /// In: bytes per row of both planes, 0 for the default. Out: the stride used.
    pub stride: u32,
    /// In: offset of plane 1, 0 for `stride * height`. Out: the offset used.
    pub uv_offset: u32,
    /// Out: minimum buffer size.
    pub size: u32,
    /// Out: 1 or 2.
    pub planes: u32,
    /// Out: rows of plane 1, 0 if none.
    pub uv_height: u32,
    /// In: CSI-2 data type of the stream ([`dt`]).
    pub data_type: u32,
    /// 0: whole-frame mode (only done/aborted records). n: a capturing record at
    /// frame start and every n received rows.
    pub progress_step: u32,
    /// In: CSI-2 virtual channel, 0..3.
    pub virtual_channel: u32,
    /// In: data lanes the transmitter uses, 0 for all wired. Out: the lanes used.
    pub lanes: u32,
    /// In: D-PHY lane rate, bit/s per lane.
    pub lane_rate: u64,
    /// In: frame rate (frame-end watchdog), 0/0 if unknown.
    pub fps_num: u32,
    pub fps_den: u32,
    pub reserved: [u32; 4],
}

impl Format {
    /// The stream `width` x `height` of `data_type` at `lane_rate` bit/s per
    /// lane (all wired lanes, virtual channel 0), stored as `fourcc`.
    pub fn new(
        width: u32,
        height: u32,
        fourcc: u32,
        data_type: u32,
        lane_rate: u64,
        progress_step: u32,
    ) -> Format {
        Format {
            width,
            height,
            fourcc,
            data_type,
            lane_rate,
            progress_step,
            ..Default::default()
        }
    }
}

#[repr(C)]
#[derive(Debug, Default)]
struct BufferArg {
    fd: i32,
    index: u32,
    reserved: [u32; 2],
}

/// Counters since open (`struct vicap_stats`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Frame starts.
    pub frames: u64,
    /// Done records produced.
    pub done: u64,
    /// Frames captured into the discard area (no buffer queued).
    pub dropped: u64,
    /// Aborted records produced.
    pub aborted: u64,
    /// Failed frames requeued silently (never reported).
    pub recycled: u64,
    /// Hardware resynchronisations after a fault.
    pub recoveries: u64,
    pub reserved0: u64,
    pub size_errs: u64,
    pub overflows: u64,
    pub bus_errs: u64,
    pub timeouts: u64,
    pub seq_errs: u64,
    pub bw_lacks: u64,
    /// Frames with a CSI-2 packet error ([`flags::LINK_ERR`]).
    pub link_errs: u64,
    pub reserved: [u64; 2],
}

/// One entry of `read()` (`struct vicap_record`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    /// `enum vicap_record_type`; see [`Record::kind`].
    pub kind_raw: u32,
    /// Buffer index.
    pub index: u32,
    /// Start count since open: the stream the frame belongs to.
    pub generation: u32,
    /// Frame number since start, counting discarded frames (a gap = drops).
    pub sequence: u32,
    /// Capturing: rows ready. Done: the height. Aborted: rows reported ready.
    pub rows: u32,
    /// [`flags`].
    pub flags: u32,
    /// 16-bit CSI-2 frame number of the frame start packet.
    pub frame_num: u32,
    pub reserved0: u32,
    /// CLOCK_MONOTONIC ns of the frame start interrupt.
    pub ts_start: u64,
    /// CLOCK_MONOTONIC ns of the event behind this state; for done the DMA end.
    pub ts: u64,
    pub reserved: [u32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    /// Frame in progress, `rows` ready.
    Capturing,
    /// Frame complete, buffer back.
    Done,
    /// Frame failed, buffer back; `flags` say why.
    Aborted,
    Unknown(u32),
}

impl Record {
    pub fn kind(&self) -> RecordKind {
        match self.kind_raw {
            1 => RecordKind::Capturing,
            2 => RecordKind::Done,
            3 => RecordKind::Aborted,
            n => RecordKind::Unknown(n),
        }
    }

    /// Done or aborted: the buffer is back with userspace.
    pub fn is_terminal(&self) -> bool {
        matches!(self.kind(), RecordKind::Done | RecordKind::Aborted)
    }
}

const _: () = assert!(std::mem::size_of::<Caps>() == 176);
const _: () = assert!(std::mem::size_of::<Format>() == 80);
const _: () = assert!(std::mem::size_of::<BufferArg>() == 16);
const _: () = assert!(std::mem::size_of::<Record>() == 64);
const _: () = assert!(std::mem::size_of::<Stats>() == 128);

mod ioc {
    use super::*;
    const MAGIC: u8 = 0xA9;
    nix::ioctl_readwrite!(set_format, MAGIC, 0x01, Format);
    nix::ioctl_write_ptr!(buf_add, MAGIC, 0x02, BufferArg);
    nix::ioctl_write_ptr!(buf_del, MAGIC, 0x03, BufferArg);
    nix::ioctl_write_ptr!(queue, MAGIC, 0x04, u32);
    nix::ioctl_none!(start, MAGIC, 0x05);
    nix::ioctl_none!(stop, MAGIC, 0x06);
    nix::ioctl_read!(get_stats, MAGIC, 0x07, Stats);
    nix::ioctl_read!(get_caps, MAGIC, 0x08, Caps);
}

/// The open capture device. Exclusive: a second open fails with `EBUSY`.
/// Closing it stops the stream. Opened non-blocking: poll the fd for
/// readability, then [`Vicap::read_records`].
#[derive(Debug)]
pub struct Vicap {
    fd: OwnedFd,
}

fn io<T>(r: nix::Result<T>) -> io::Result<()> {
    r.map(|_| ()).map_err(io::Error::from)
}

impl Vicap {
    pub fn open() -> io::Result<Vicap> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(DEVICE)?;
        Ok(Vicap { fd: f.into() })
    }

    /// Lanes, lane rates and formats the receiver takes.
    pub fn caps(&self) -> io::Result<Caps> {
        let mut c = Caps::default();
        io(unsafe { ioc::get_caps(self.fd.as_raw_fd(), &mut c) })?;
        Ok(c)
    }

    /// Set the link, the layout and the mode (stopped only); fills in the
    /// output fields. Queued buffers go back to userspace.
    pub fn set_format(&self, fmt: &mut Format) -> io::Result<()> {
        io(unsafe { ioc::set_format(self.fd.as_raw_fd(), fmt) })
    }

    /// Register a dma-buf in slot `index` (`EBUSY` if taken). The kernel keeps
    /// its own reference.
    pub fn add_buffer(&self, index: u32, buf: BorrowedFd<'_>) -> io::Result<()> {
        let arg = BufferArg {
            fd: buf.as_raw_fd(),
            index,
            ..Default::default()
        };
        io(unsafe { ioc::buf_add(self.fd.as_raw_fd(), &arg) })
    }

    /// Remove slot `index`; also takes a queued buffer back. `EBUSY` while the
    /// capture holds it or its terminal record is unread.
    pub fn remove_buffer(&self, index: u32) -> io::Result<()> {
        let arg = BufferArg {
            index,
            ..Default::default()
        };
        io(unsafe { ioc::buf_del(self.fd.as_raw_fd(), &arg) })
    }

    /// Hand buffer `index` to the capture.
    pub fn queue(&self, index: u32) -> io::Result<()> {
        io(unsafe { ioc::queue(self.fd.as_raw_fd(), &index) })
    }

    /// Power the D-PHY and the CSI-2 host and start streaming; the
    /// transmitter may start now.
    pub fn start(&self) -> io::Result<()> {
        io(unsafe { ioc::start(self.fd.as_raw_fd()) })
    }

    /// Stop streaming: every buffer goes back to userspace, pending records
    /// are dropped.
    pub fn stop(&self) -> io::Result<()> {
        io(unsafe { ioc::stop(self.fd.as_raw_fd()) })
    }

    pub fn stats(&self) -> io::Result<Stats> {
        let mut s = Stats::default();
        io(unsafe { ioc::get_stats(self.fd.as_raw_fd(), &mut s) })?;
        Ok(s)
    }

    /// Append the pending records to `out` without blocking; returns how many
    /// were read (0: none pending). `EPIPE`: not streaming and nothing pending.
    pub fn read_records(&self, out: &mut Vec<Record>) -> io::Result<usize> {
        let mut buf = [Record::default(); 16];
        let mut total = 0;
        loop {
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    std::mem::size_of_val(&buf),
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                return match e.raw_os_error() {
                    Some(libc::EAGAIN) => Ok(total),
                    Some(libc::EINTR) => continue,
                    Some(libc::EPIPE) if total > 0 => Ok(total),
                    _ => Err(e),
                };
            }
            let n = n as usize / std::mem::size_of::<Record>();
            out.extend_from_slice(&buf[..n]);
            total += n;
            if n < buf.len() {
                return Ok(total);
            }
        }
    }
}

impl AsFd for Vicap {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl AsRawFd for Vicap {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}
