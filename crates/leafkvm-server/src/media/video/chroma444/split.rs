// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! 4:4:4 source -> one 2W x H NV12 carrier with a Haar-difference layout.
//!
//! For each source U/V block `a b / c d`, left UV holds the rounded
//! average `(a+b+c+d+2)>>2`; left Y is original Y. Right Y holds
//! `128+((a-b+1)>>1)` on the top row and `128+((c-d+1)>>1)` below.
//! Right UV holds `128+((a+b-c-d+2)>>2)`. Detail bytes saturate to 0..255.
//! Both right-hand planes place U detail in their left half and V detail
//! in their right half. Flat chroma therefore gives a constant 128 right
//! half. Reconstruction is `average +/- vertical +/- horizontal`.
//!
//! The fused unpack/RGB conversion/Haar loop works per captured row pair:
//! NEON on aarch64, with a bit-exact scalar tail handler.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InFormat {
    /// Packed R,G,B bytes (V4L2 RGB3); converted BT.709 full range.
    Rgb24,
    /// Packed B,G,R bytes (V4L2 BGR3); converted BT.709 full range.
    Bgr24,
    /// Packed Y,U,V bytes (V4L2 YUV3, HDMI YCbCr 4:4:4); split only.
    Yuv24,
}

pub fn nv12_size(w: usize, h: usize) -> usize {
    w * h * 3 / 2
}

/// A packed source frame; `stride` is bytes per line.
#[derive(Clone, Copy)]
pub struct Src<'a> {
    pub data: &'a [u8],
    pub fmt: InFormat,
    pub w: usize,
    pub h: usize,
    pub stride: usize,
}

/// Haar right-Y sample: 128 + floor((a - b + 1) / 2), saturated.
#[inline]
fn haar_h(a: u8, b: u8) -> u8 {
    (128 + ((a as i32 - b as i32 + 1) >> 1)).min(255) as u8
}

/// Haar right-UV sample from the row-pair sums: 128 + floor((s0 - s1 + 2) / 4), saturated.
#[inline]
fn haar_v(s0: u16, s1: u16) -> u8 {
    (128 + ((s0 as i32 - s1 as i32 + 2) >> 2)).min(255) as u8
}

// ---- scalar -----------------------------------------------------------------

/// BT.709 full range, 8-bit fixed point.
#[inline]
fn rgb_to_yuv(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    (
        ((54 * r + 183 * g + 19 * b + 128) >> 8) as u8,
        (((-29 * r - 99 * g + 128 * b + 128) >> 8) + 128).clamp(0, 255) as u8,
        (((128 * r - 116 * g - 12 * b + 128) >> 8) + 128).clamp(0, 255) as u8,
    )
}

/// 444 values of row `r`, columns `x0..x0 + y.len()`.
fn load_row(s: &Src, r: usize, x0: usize, y: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    let n = y.len();
    let o = r * s.stride + 3 * x0;
    for (i, p) in s.data[o..o + 3 * n].chunks_exact(3).enumerate() {
        (y[i], u[i], v[i]) = match s.fmt {
            InFormat::Rgb24 => rgb_to_yuv(p[0], p[1], p[2]),
            InFormat::Bgr24 => rgb_to_yuv(p[2], p[1], p[0]),
            InFormat::Yuv24 => (p[0], p[1], p[2]),
        };
    }
}

/// Output rows of one row pair (full-width slices).
struct PairOut<'a> {
    my: [&'a mut [u8]; 2],
    muv: &'a mut [u8],
    ay: [&'a mut [u8]; 2],
    auv: &'a mut [u8],
}

/// Scalar split of columns `x0..x1` (both even) of row pair `j`.
fn pair_scalar(s: &Src, j: usize, x0: usize, x1: usize, o: &mut PairOut) {
    let (w, n) = (s.w, x1 - x0);
    let hw = w / 2;
    let mut t = vec![0u8; 6 * n];
    let (y, rest) = t.split_at_mut(2 * n);
    let (u, v) = rest.split_at_mut(2 * n);
    for k in 0..2 {
        let (a, b) = (k * n, (k + 1) * n);
        load_row(s, 2 * j + k, x0, &mut y[a..b], &mut u[a..b], &mut v[a..b]);
        o.my[k][x0..x1].copy_from_slice(&y[a..b]);
        for i in (0..n).step_by(2) {
            let c = (x0 + i) / 2;
            o.ay[k][c] = haar_h(u[a + i], u[a + i + 1]);
            o.ay[k][hw + c] = haar_h(v[a + i], v[a + i + 1]);
        }
    }
    for i in (0..n).step_by(2) {
        let c = (x0 + i) / 2;
        let q = |p: &[u8]| {
            ((p[i] as u16 + p[i + 1] as u16 + p[n + i] as u16 + p[n + i + 1] as u16 + 2) >> 2) as u8
        };
        o.muv[2 * c] = q(u);
        o.muv[2 * c + 1] = q(v);
        let s = |p: &[u8], r: usize| p[r + i] as u16 + p[r + i + 1] as u16;
        o.auv[c] = haar_v(s(u, 0), s(u, n));
        o.auv[hw + c] = haar_v(s(v, 0), s(v, n));
    }
}

// ---- NEON -------------------------------------------------------------------

#[cfg(target_arch = "aarch64")]
mod neon {
    use super::{InFormat, PairOut, Src};
    use core::arch::aarch64::*;

    /// 16 RGB pixels -> Y, U, V; bit-exact with `rgb_to_yuv`. 16-bit lanes:
    /// Y's sum is <= 65280 (unsigned); U/V's are in [-32640, 32640], so the
    /// wrapping u16 multiply-subtract read back as i16 is exact, and the
    /// rounding shift does not overflow.
    #[inline(always)]
    unsafe fn rgb2yuv(
        r: uint8x16_t,
        g: uint8x16_t,
        b: uint8x16_t,
    ) -> (uint8x16_t, uint8x16_t, uint8x16_t) {
        #[inline(always)]
        unsafe fn half(
            r: uint8x8_t,
            g: uint8x8_t,
            b: uint8x8_t,
        ) -> (uint8x8_t, uint8x8_t, uint8x8_t) {
            let y = vmlal_u8(
                vmlal_u8(vmull_u8(r, vdup_n_u8(54)), g, vdup_n_u8(183)),
                b,
                vdup_n_u8(19),
            );
            let u = vmlsl_u8(
                vmlsl_u8(vmull_u8(b, vdup_n_u8(128)), r, vdup_n_u8(29)),
                g,
                vdup_n_u8(99),
            );
            let v = vmlsl_u8(
                vmlsl_u8(vmull_u8(r, vdup_n_u8(128)), g, vdup_n_u8(116)),
                b,
                vdup_n_u8(12),
            );
            let c = vdupq_n_s16(128);
            (
                vrshrn_n_u16::<8>(y),
                vqmovun_s16(vaddq_s16(vrshrq_n_s16::<8>(vreinterpretq_s16_u16(u)), c)),
                vqmovun_s16(vaddq_s16(vrshrq_n_s16::<8>(vreinterpretq_s16_u16(v)), c)),
            )
        }
        let (yl, ul, vl) = half(vget_low_u8(r), vget_low_u8(g), vget_low_u8(b));
        let (yh, uh, vh) = half(vget_high_u8(r), vget_high_u8(g), vget_high_u8(b));
        (
            vcombine_u8(yl, yh),
            vcombine_u8(ul, uh),
            vcombine_u8(vl, vh),
        )
    }

    /// 16 pixels of row `r` at column `x` as (Y, U, V).
    #[inline(always)]
    unsafe fn load16(s: &Src, r: usize, x: usize) -> (uint8x16_t, uint8x16_t, uint8x16_t) {
        let px = vld3q_u8(s.data.as_ptr().add(r * s.stride + 3 * x));
        match s.fmt {
            InFormat::Rgb24 => rgb2yuv(px.0, px.1, px.2),
            InFormat::Bgr24 => rgb2yuv(px.2, px.1, px.0),
            InFormat::Yuv24 => (px.0, px.1, px.2),
        }
    }

    /// Sequential non-temporal copy of `len` (a multiple of 16) bytes.
    #[inline(always)]
    unsafe fn flush(dst: *mut u8, src: *const u8, len: usize) {
        let mut x = 0;
        while x + 32 <= len {
            let (a, b) = (vld1q_u8(src.add(x)), vld1q_u8(src.add(x + 16)));
            core::arch::asm!(
                "stnp {0:q}, {1:q}, [{2}]",
                in(vreg) a, in(vreg) b, in(reg) dst.add(x),
                options(nostack, preserves_flags)
            );
            x += 32;
        }
        if x < len {
            vst1q_u8(dst.add(x), vld1q_u8(src.add(x)));
        }
    }

    /// 2x2 rounded average of 32 columns (two 16-vectors per row) -> 16.
    #[inline(always)]
    unsafe fn avg2x2(
        r0a: uint8x16_t,
        r0b: uint8x16_t,
        r1a: uint8x16_t,
        r1b: uint8x16_t,
    ) -> uint8x16_t {
        let a = vpadalq_u8(vpaddlq_u8(r0a), r1a);
        let b = vpadalq_u8(vpaddlq_u8(r0b), r1b);
        vcombine_u8(vrshrn_n_u16::<2>(a), vrshrn_n_u16::<2>(b))
    }

    /// Haar right-Y of 32 columns -> 16: 128 + floor((even - odd + 1) / 2),
    /// saturated (= sat(hadd(even, !odd) + 1); bit-exact with `haar_h`).
    #[inline(always)]
    unsafe fn haar_h(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        vqaddq_u8(
            vhaddq_u8(vuzp1q_u8(a, b), vmvnq_u8(vuzp2q_u8(a, b))),
            vdupq_n_u8(1),
        )
    }

    /// Haar right-UV from 8+8 row-pair sums: sat((s0 + 514 - s1) >> 2) (= `haar_v`).
    #[inline(always)]
    unsafe fn haar_v(
        s0a: uint16x8_t,
        s0b: uint16x8_t,
        s1a: uint16x8_t,
        s1b: uint16x8_t,
    ) -> uint8x16_t {
        let k = vdupq_n_u16(514);
        let d = |s0, s1| vqshrn_n_u16::<2>(vsubq_u16(vaddq_u16(s0, k), s1));
        vcombine_u8(d(s0a, s1a), d(s0b, s1b))
    }

    /// Columns `0..w32` (a multiple of 32) of row pair `j`. The six output
    /// rows are built in `stage` (6 * w bytes, L1-resident) and flushed to
    /// `o` with sequential STNP at the end: writing them directly,
    /// interleaved 16-32 B at a time, keeps the A53 out of write-streaming
    /// mode and costs a DRAM read per byte written (write-allocate).
    #[inline(always)]
    pub(super) unsafe fn pair(s: &Src, j: usize, w32: usize, o: &mut PairOut, stage: *mut u8) {
        let (w, hw) = (s.w, s.w / 2);
        let out = [
            o.my[0].as_mut_ptr(),
            o.my[1].as_mut_ptr(),
            o.muv.as_mut_ptr(),
            o.ay[0].as_mut_ptr(),
            o.ay[1].as_mut_ptr(),
            o.auv.as_mut_ptr(),
        ];
        let rows = [0, 1, 2, 3, 4, 5].map(|k| stage.add(k * w));
        let [my0, my1, muv, ay0, ay1, auv] = rows;
        let (r0, r1) = (2 * j, 2 * j + 1);
        let mut x = 0;
        while x < w32 {
            let (y0a, u0a, v0a) = load16(s, r0, x);
            let (y0b, u0b, v0b) = load16(s, r0, x + 16);
            let (y1a, u1a, v1a) = load16(s, r1, x);
            let (y1b, u1b, v1b) = load16(s, r1, x + 16);
            let c = x / 2; // chroma column of this chunk
            vst1q_u8(my0.add(x), y0a);
            vst1q_u8(my0.add(x + 16), y0b);
            vst1q_u8(my1.add(x), y1a);
            vst1q_u8(my1.add(x + 16), y1b);
            let mu = avg2x2(u0a, u0b, u1a, u1b);
            let mv = avg2x2(v0a, v0b, v1a, v1b);
            vst2q_u8(muv.add(x), uint8x16x2_t(mu, mv));
            vst1q_u8(ay0.add(c), haar_h(u0a, u0b));
            vst1q_u8(ay0.add(hw + c), haar_h(v0a, v0b));
            vst1q_u8(ay1.add(c), haar_h(u1a, u1b));
            vst1q_u8(ay1.add(hw + c), haar_h(v1a, v1b));
            let (su0a, su0b) = (vpaddlq_u8(u0a), vpaddlq_u8(u0b));
            let (su1a, su1b) = (vpaddlq_u8(u1a), vpaddlq_u8(u1b));
            let (sv0a, sv0b) = (vpaddlq_u8(v0a), vpaddlq_u8(v0b));
            let (sv1a, sv1b) = (vpaddlq_u8(v1a), vpaddlq_u8(v1b));
            vst1q_u8(auv.add(c), haar_v(su0a, su0b, su1a, su1b));
            vst1q_u8(auv.add(hw + c), haar_v(sv0a, sv0b, sv1a, sv1b));
            x += 32;
        }
        let half = w32 / 2;
        for k in 0..3 {
            flush(out[k], rows[k], w32);
        }
        for k in [3, 4, 5] {
            flush(out[k], rows[k], half);
            flush(out[k].add(hw), rows[k].add(hw), half);
        }
    }
}

#[inline(always)]
fn pair(s: &Src, j: usize, o: &mut PairOut, stage: *mut u8) {
    #[cfg(target_arch = "aarch64")]
    let done = {
        let w32 = s.w & !31;
        // SAFETY: pack_band checked that rows 2j, 2j+1 and columns < w
        // are inside the source, PairOut rows are full width, and `stage`
        // holds 6 * w bytes.
        unsafe { neon::pair(s, j, w32, o, stage) };
        w32
    };
    #[cfg(not(target_arch = "aarch64"))]
    let done = {
        let _ = stage;
        0
    };
    if done < s.w {
        pair_scalar(s, j, done, s.w, o);
    }
}

/// Reuses the NEON staging area across captured row batches.
pub struct Packer {
    scratch: Vec<u8>,
}

impl Packer {
    pub fn new(width: usize) -> Self {
        Self {
            scratch: vec![0; 6 * width + 64],
        }
    }

    /// Source and output slices cover exactly this captured band, starting
    /// at local row zero. No uncaptured or already published rows are touched.
    pub fn pack_band(&mut self, s: &Src, y: &mut [u8], uv: &mut [u8]) {
        let (w, h) = (s.w, s.h);
        assert!(w % 2 == 0 && h > 0 && h % 2 == 0);
        assert!(s.stride >= 3 * w && s.data.len() >= s.stride * (h - 1) + 3 * w);
        assert_eq!(y.len(), 2 * w * h);
        assert_eq!(uv.len(), w * h);
        assert!(self.scratch.len() >= 6 * w + 64);
        let stride = 2 * w;
        let off = self.scratch.as_ptr().align_offset(64);
        let stage = self.scratch[off..].as_mut_ptr();
        for (j, (ys, uvs)) in y
            .chunks_mut(2 * stride)
            .zip(uv.chunks_mut(stride))
            .enumerate()
        {
            let (y0, y1) = ys.split_at_mut(stride);
            let (my0, ay0) = y0.split_at_mut(w);
            let (my1, ay1) = y1.split_at_mut(w);
            let (muv, auv) = uvs.split_at_mut(w);
            let mut out = PairOut {
                my: [my0, my1],
                ay: [ay0, ay1],
                muv,
                auv,
            };
            pair(s, j, &mut out, stage);
        }
    }
}

/// The packing coordinator and one persistent helper share each captured band
/// at a row-pair boundary. DMA access guards stay alive until both halves finish;
/// no rows may be published to the encoder before this call returns.
pub struct ParallelPacker {
    pool: rayon::ThreadPool,
    packers: [Packer; 2],
}

impl ParallelPacker {
    pub fn new(width: usize) -> Result<Self, rayon::ThreadPoolBuildError> {
        Ok(Self {
            pool: rayon::ThreadPoolBuilder::new()
                .num_threads(1) // The caller packs the other half.
                .thread_name(|_| "chroma444-cpu".into())
                .build()?,
            packers: [Packer::new(width), Packer::new(width)],
        })
    }

    pub fn pack_band(&mut self, s: &Src, y: &mut [u8], uv: &mut [u8]) {
        let top_rows = (s.h / 2) & !1;
        if top_rows == 0 {
            self.packers[0].pack_band(s, y, uv);
            return;
        }
        let top = Src {
            data: &s.data[..top_rows * s.stride],
            h: top_rows,
            ..*s
        };
        let bottom = Src {
            data: &s.data[top_rows * s.stride..],
            h: s.h - top_rows,
            ..*s
        };
        let (top_y, bottom_y) = y.split_at_mut(top_rows * 2 * s.w);
        let (top_uv, bottom_uv) = uv.split_at_mut(top_rows * s.w);
        let [a, b] = &mut self.packers;
        // Rayon joins the borrowed job even on panic, so neither output
        // slice nor source borrow can outlive the caller's DMA access guards.
        self.pool.in_place_scope(|scope| {
            scope.spawn(|_| b.pack_band(&bottom, bottom_y, bottom_uv));
            a.pack_band(&top, top_y, top_uv);
        });
    }
}
