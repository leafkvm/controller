// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Right-edge / guard test of one capture: the stream the bridge reports,
//! captured into buffers pre-filled with 0xA5 (plus a guard area after the
//! layout's size), whole-frame mode.
//!
//! ```text
//! vicap_edge [--frames N] [--width W] [--height H] [--stride BYTES] [--step ROWS]
//!            [--nv12 1] [--guard BYTES] [--out FILE]
//! ```
//!
//! Prints the format the driver chose, the record counts, the driver stats,
//! for the dumped frame (the last DONE one) the highest written byte of each
//! row within the stride (from the end of the row: first byte that is not
//! 0xA5 any more), and whether the guard area is untouched. The raw buffer
//! (layout size + guard) goes to `--out` (default /tmp/edge.raw).
//! `--nv12 1` stores a YUV422 stream as NV12 (chroma averaged over row
//! pairs); `--step` selects progressive mode and counts its records.
//! leafkvm-server must be stopped (single opener, bridge negotiation).

use std::os::fd::AsFd;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use dbus::arg::{prop_cast, PropMap};
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties as _;
use dbus::blocking::Connection;
use leafkvm_vicap::{dt, fourcc, Format, Record, RecordKind, Vicap};
use rk_dma_buf_mem::DmaBuffer;

const IFACE: &str = "org.leafkvm.Bridge1";
const FILL: u8 = 0xA5;

fn arg(args: &[String], name: &str, default: u64) -> u64 {
    match args.iter().position(|a| a == name) {
        Some(i) => args[i + 1].parse().expect("number"),
        None => default,
    }
}

fn get<T: Default + Clone + 'static>(m: &PropMap, k: &str) -> T {
    prop_cast::<T>(m, k).cloned().unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let frames = arg(&args, "--frames", 60);
    let guard = arg(&args, "--guard", 65536) as usize;
    let out = match args.iter().position(|a| a == "--out") {
        Some(i) => args[i + 1].clone(),
        None => "/tmp/edge.raw".into(),
    };

    let conn = Connection::new_system().expect("system bus");
    let proxy = conn.with_proxy(
        "org.leafkvm.Bridge",
        "/org/leafkvm/Bridge",
        Duration::from_secs(2),
    );
    let m: PropMap = proxy.get(IFACE, "Video").expect("Video property");
    let (seq, present): (u32, bool) = (get(&m, "sequence"), get(&m, "present"));
    let (w, h): (u32, u32) = (get(&m, "width"), get(&m, "height"));
    let data_type: u32 = get(&m, "data_type");
    let encoding: String = get(&m, "encoding");
    let lane_rate: u64 = get(&m, "lane_rate");
    let (lanes, vc): (u32, u32) = (get(&m, "lanes"), get(&m, "virtual_channel"));
    let (pclk, ht, vt): (u64, u32, u32) = (
        get(&m, "pixel_clock"),
        get(&m, "h_total"),
        get(&m, "v_total"),
    );
    println!("report {seq}: present {present} {w}x{h} {encoding} dt {data_type:#x} {lanes} lanes {lane_rate}");
    assert!(present, "no video");
    let fcc = match (data_type, encoding.as_str()) {
        (dt::RGB888, "yuv444") => fourcc::YUV24,
        (dt::RGB888, _) => fourcc::BGR24,
        (dt::YUV422_8, _) if arg(&args, "--nv12", 0) == 0 => fourcc::NV16,
        _ => fourcc::NV12,
    };
    let width = arg(&args, "--width", w as u64) as u32;

    let vicap = Vicap::open().expect("open /dev/vicap");
    let height = arg(&args, "--height", h as u64) as u32;
    let step = arg(&args, "--step", 0) as u32;
    let mut fmt = Format::new(width, height, fcc, data_type, lane_rate, step);
    fmt.lanes = lanes;
    fmt.virtual_channel = vc;
    fmt.stride = arg(&args, "--stride", 0) as u32;
    fmt.fps_num = pclk as u32;
    fmt.fps_den = ht * vt;
    if let Err(e) = vicap.set_format(&mut fmt) {
        println!("SET_FORMAT {width}x{height}: {e}");
        std::process::exit(2);
    }
    println!(
        "format {}x{} stride {} size {} planes {} uv_offset {}",
        fmt.width, fmt.height, fmt.stride, fmt.size, fmt.planes, fmt.uv_offset
    );
    let len = fmt.size as usize + guard;
    let mut bufs = Vec::new();
    for i in 0..4u32 {
        let mut b = DmaBuffer::new(len).expect("dma buffer");
        b.write().fill(FILL);
        vicap.add_buffer(i, b.as_fd()).expect("add buffer");
        vicap.queue(i).expect("queue");
        bufs.push(b);
    }
    vicap.start().expect("start");
    if let Err(e) = proxy.method_call::<(), _, _, _>(IFACE, "SetStreaming", (true, seq)) {
        println!("SetStreaming: {e}");
    }

    let t0 = Instant::now();
    let (mut done, mut aborted, mut capturing, mut last_done) = (0u64, 0u64, 0u64, None);
    let mut flags_seen = 0u32;
    let mut recs: Vec<Record> = Vec::new();
    while done < frames && t0.elapsed() < Duration::from_secs(15) {
        let mut p = libc::pollfd {
            fd: vicap.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut p, 1, 200) };
        recs.clear();
        if vicap.read_records(&mut recs).is_err() {
            continue;
        }
        for r in &recs {
            match r.kind() {
                RecordKind::Done => {
                    done += 1;
                    flags_seen |= r.flags;
                    last_done = Some(r.index);
                    if done < frames {
                        vicap.queue(r.index).expect("requeue");
                    }
                }
                RecordKind::Aborted => {
                    aborted += 1;
                    flags_seen |= r.flags;
                    println!(
                        "aborted: index {} rows {} flags {:#x}",
                        r.index, r.rows, r.flags
                    );
                    vicap.queue(r.index).expect("requeue");
                }
                RecordKind::Capturing => capturing += 1,
                _ => {}
            }
        }
    }
    let _ = proxy.method_call::<(), _, _, _>(IFACE, "SetStreaming", (false, seq));
    vicap.stop().expect("stop");
    let st = vicap.stats().expect("stats");
    println!(
        "done {done} aborted {aborted} capturing {capturing} flags {flags_seen:#x} in {:.2}s",
        t0.elapsed().as_secs_f64()
    );
    println!("stats {st:?}");

    let Some(idx) = last_done else {
        println!("no DONE frame");
        std::process::exit(1);
    };
    let data = bufs[idx as usize].read();
    std::fs::write(&out, &data[..]).expect("write raw");
    let stride = fmt.stride as usize;
    let rows = if fmt.planes == 2 {
        fmt.uv_offset as usize / stride + fmt.uv_height as usize
    } else {
        fmt.height as usize
    };
    // highest written byte per row: histogram of the row's written length
    let mut hist = std::collections::BTreeMap::new();
    for y in 0..rows {
        let row = &data[y * stride..(y + 1) * stride];
        let mut n = stride;
        while n > 0 && row[n - 1] == FILL {
            n -= 1;
        }
        *hist.entry(n).or_insert(0u32) += 1;
    }
    println!("written bytes per row (row length -> rows): {hist:?}");
    let g = &data[fmt.size as usize..];
    let dirty = g.iter().filter(|&&b| b != FILL).count();
    println!("guard {} bytes after size: {dirty} changed", g.len());
    println!("raw frame (buffer {idx}) -> {out}");
}
