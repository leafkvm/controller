// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase 0 RV1126B micro-benchmark:
//! 1. Reed-Solomon GF(2^8) FEC: `fec-rs` (scalar on AArch64) vs pure-Rust AArch64 NEON (`vqtbl1q_u8`)
//! 2. Opus CBR LowDelay audio encoding at 5 ms / 10 ms (48 kHz direct vs 44.1 kHz rubato FFT resampler)

use std::time::Instant;

use fec_rs::ReedSolomon;

const PACKET_SIZE: usize = 1392; // Standard Moonlight LAN video shard size

/// GF(2^8) multiplication with polynomial 0x11d (same as Moonlight / nanors / fec-rs).
#[inline]
const fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    let mut i = 0;
    while i < 8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1d;
        }
        b >>= 1;
        i += 1;
    }
    p
}

/// Pure-Rust GF(2^8) Reed-Solomon encoder using AArch64 NEON `vqtbl1q_u8` split-nibble tables.
/// Extracts the exact systematic parity matrix from `fec_rs::ReedSolomon` once in `new()`,
/// guaranteeing bit-for-bit compatibility with Moonlight / `fec-rs`.
struct NeonReedSolomon {
    data_shards: usize,
    parity_shards: usize,
    /// Flattened [parity][data] -> (lo_table, hi_table)
    tables: Vec<([u8; 16], [u8; 16])>,
    /// Raw coefficients [parity][data] for scalar tail / non-aarch64 fallback
    coeffs: Vec<u8>,
}

impl NeonReedSolomon {
    fn new(data_shards: usize, parity_shards: usize) -> Self {
        let rs = ReedSolomon::new(data_shards, parity_shards).expect("valid RS params");
        let total = data_shards + parity_shards;
        let mut coeffs = vec![0u8; parity_shards * data_shards];

        // Probe basis vectors (1 byte per shard) to extract the exact systematic parity matrix.
        for d in 0..data_shards {
            let mut buf = vec![[0u8; 1]; total];
            buf[d][0] = 1;
            let mut slices: Vec<&mut [u8]> = buf.iter_mut().map(|s| s.as_mut_slice()).collect();
            rs.encode(&mut slices).expect("basis encode");
            for p in 0..parity_shards {
                coeffs[p * data_shards + d] = buf[data_shards + p][0];
            }
        }

        let mut tables = Vec::with_capacity(coeffs.len());
        for &c in &coeffs {
            let mut lo = [0u8; 16];
            let mut hi = [0u8; 16];
            for x in 0..16u8 {
                lo[x as usize] = gf_mul(c, x);
                hi[x as usize] = gf_mul(c, x << 4);
            }
            tables.push((lo, hi));
        }

        Self {
            data_shards,
            parity_shards,
            tables,
            coeffs,
        }
    }

    fn encode(&self, shards: &mut [&mut [u8]]) {
        assert_eq!(shards.len(), self.data_shards + self.parity_shards);
        let (data, parity) = shards.split_at_mut(self.data_shards);
        let len = data[0].len();

        for (p_idx, p_shard) in parity.iter_mut().enumerate() {
            p_shard.fill(0);
            for (d_idx, d_shard) in data.iter().enumerate() {
                let idx = p_idx * self.data_shards + d_idx;
                let coeff = self.coeffs[idx];
                if coeff == 0 {
                    continue;
                }
                if coeff == 1 {
                    xor_slice(p_shard, d_shard);
                    continue;
                }
                let (lo_tbl, hi_tbl) = &self.tables[idx];
                #[cfg(target_arch = "aarch64")]
                unsafe {
                    gf_mul_add_neon(p_shard, d_shard, lo_tbl, hi_tbl);
                }
                #[cfg(not(target_arch = "aarch64"))]
                {
                    let _ = (lo_tbl, hi_tbl, len);
                    for (dst, &src) in p_shard.iter_mut().zip(d_shard.iter()) {
                        *dst ^= gf_mul(coeff, src);
                    }
                }
            }
        }
        let _ = len;
    }
}

#[inline]
fn xor_slice(dst: &mut [u8], src: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let len = dst.len();
        let mut i = 0;
        let dp = dst.as_mut_ptr();
        let sp = src.as_ptr();
        while i + 16 <= len {
            let a = vld1q_u8(dp.add(i));
            let b = vld1q_u8(sp.add(i));
            vst1q_u8(dp.add(i), veorq_u8(a, b));
            i += 16;
        }
        while i < len {
            *dp.add(i) ^= *sp.add(i);
            i += 1;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            *d ^= s;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn gf_mul_add_neon(dst: &mut [u8], src: &[u8], lo_tbl: &[u8; 16], hi_tbl: &[u8; 16]) {
    use std::arch::aarch64::*;
    let len = dst.len();
    let dp = dst.as_mut_ptr();
    let sp = src.as_ptr();

    let v_lo_tbl = vld1q_u8(lo_tbl.as_ptr());
    let v_hi_tbl = vld1q_u8(hi_tbl.as_ptr());
    let mask_0f = vdupq_n_u8(0x0f);

    let mut i = 0;
    while i + 32 <= len {
        let s0 = vld1q_u8(sp.add(i));
        let s1 = vld1q_u8(sp.add(i + 16));
        let d0 = vld1q_u8(dp.add(i));
        let d1 = vld1q_u8(dp.add(i + 16));

        let lo0 = vandq_u8(s0, mask_0f);
        let hi0 = vshrq_n_u8::<4>(s0);
        let p0 = veorq_u8(vqtbl1q_u8(v_lo_tbl, lo0), vqtbl1q_u8(v_hi_tbl, hi0));

        let lo1 = vandq_u8(s1, mask_0f);
        let hi1 = vshrq_n_u8::<4>(s1);
        let p1 = veorq_u8(vqtbl1q_u8(v_lo_tbl, lo1), vqtbl1q_u8(v_hi_tbl, hi1));

        vst1q_u8(dp.add(i), veorq_u8(d0, p0));
        vst1q_u8(dp.add(i + 16), veorq_u8(d1, p1));
        i += 32;
    }
    while i + 16 <= len {
        let s0 = vld1q_u8(sp.add(i));
        let d0 = vld1q_u8(dp.add(i));
        let lo0 = vandq_u8(s0, mask_0f);
        let hi0 = vshrq_n_u8::<4>(s0);
        let p0 = veorq_u8(vqtbl1q_u8(v_lo_tbl, lo0), vqtbl1q_u8(v_hi_tbl, hi0));
        vst1q_u8(dp.add(i), veorq_u8(d0, p0));
        i += 16;
    }
    while i < len {
        let b = *sp.add(i);
        let prod = lo_tbl[(b & 0x0f) as usize] ^ hi_tbl[(b >> 4) as usize];
        *dp.add(i) ^= prod;
        i += 1;
    }
}

fn bench_fec() {
    println!("=== FEC Benchmark (packet_size = {PACKET_SIZE} B, 60 fps) ===");
    println!(
        "{:<24} {:>6} {:>6} | {:>10} {:>9} {:>9} | {:>10} {:>9} {:>9} | {:>7}",
        "Scenario",
        "Data",
        "Parity",
        "fec-rs us",
        "1-core %",
        "4-core %",
        "NEON us",
        "1-core %",
        "4-core %",
        "Speedup"
    );

    let scenarios = [
        ("1080p60 20Mbps FEC10%", 31usize, 4usize),
        ("1080p60 20Mbps FEC20%", 31, 7),
        ("1080p60 30Mbps FEC10%", 46, 5),
        ("1080p60 30Mbps FEC20%", 46, 10),
        ("1080p60 50Mbps FEC10%", 77, 8),
        ("1080p60 50Mbps FEC20%", 77, 16),
        ("IDR spike 150KB FEC20%", 111, 23),
    ];

    for (name, data_shards, parity_shards) in scenarios {
        let total = data_shards + parity_shards;
        let rs_ref = ReedSolomon::new(data_shards, parity_shards).unwrap();
        let rs_neon = NeonReedSolomon::new(data_shards, parity_shards);

        let mut buf_ref: Vec<Vec<u8>> = (0..total)
            .map(|s| {
                if s < data_shards {
                    (0..PACKET_SIZE)
                        .map(|i| ((s * 131 + i * 17 + 7) & 0xff) as u8)
                        .collect()
                } else {
                    vec![0u8; PACKET_SIZE]
                }
            })
            .collect();
        let mut buf_neon = buf_ref.clone();

        // Correctness check: must match fec-rs byte-for-byte!
        {
            let mut s_ref: Vec<&mut [u8]> = buf_ref.iter_mut().map(|v| v.as_mut_slice()).collect();
            rs_ref.encode(&mut s_ref).unwrap();
            let mut s_neon: Vec<&mut [u8]> =
                buf_neon.iter_mut().map(|v| v.as_mut_slice()).collect();
            rs_neon.encode(&mut s_neon);
            for p in data_shards..total {
                assert_eq!(
                    buf_ref[p], buf_neon[p],
                    "NEON parity mismatch at scenario={name} parity={p}"
                );
            }
        }

        let iters = 120; // 2 seconds @ 60 fps

        // Time fec-rs
        let t0 = Instant::now();
        for _ in 0..iters {
            let mut s_ref: Vec<&mut [u8]> = buf_ref.iter_mut().map(|v| v.as_mut_slice()).collect();
            rs_ref.encode(&mut s_ref).unwrap();
        }
        let fec_rs_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

        // Time NEON
        let t1 = Instant::now();
        for _ in 0..iters {
            let mut s_neon: Vec<&mut [u8]> =
                buf_neon.iter_mut().map(|v| v.as_mut_slice()).collect();
            rs_neon.encode(&mut s_neon);
        }
        let neon_us = t1.elapsed().as_secs_f64() * 1e6 / iters as f64;

        let frame_budget_us = 1_000_000.0 / 60.0;
        let ref_1c = fec_rs_us / frame_budget_us * 100.0;
        let ref_4c = ref_1c / 4.0;
        let neon_1c = neon_us / frame_budget_us * 100.0;
        let neon_4c = neon_1c / 4.0;
        let speedup = fec_rs_us / neon_us;

        println!(
            "{:<24} {:>6} {:>6} | {:>10.1} {:>8.1}% {:>8.1}% | {:>10.1} {:>8.1}% {:>8.1}% | {:>6.2}x",
            name, data_shards, parity_shards, fec_rs_us, ref_1c, ref_4c, neon_us, neon_1c, neon_4c, speedup
        );
    }
    println!("All NEON parity outputs verified byte-for-byte identical to fec-rs!");
}

#[cfg(feature = "device")]
fn bench_audio() {
    use rubato::Resampler as _;

    println!("\n=== Audio Opus CBR LowDelay Benchmark (48 kHz stereo, 96 kbps) ===");
    println!(
        "{:<34} {:>10} {:>10} {:>10}",
        "Scenario", "us/packet", "1-core %", "4-core %"
    );

    for (frame_ms, samples_48k) in [(5usize, 240usize), (10usize, 480usize)] {
        let mut opus =
            opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::LowDelay)
                .expect("opus encoder");
        opus.set_bitrate(opus::Bitrate::Bits(96_000)).unwrap();
        opus.set_vbr(false).unwrap();

        // Generate 440Hz sine wave
        let mut pcm = vec![0i16; samples_48k * 2];
        for i in 0..samples_48k {
            let v =
                ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / 48_000.0).sin() * 12000.0) as i16;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        let mut out = vec![0u8; 512];

        // Warmup
        for _ in 0..20 {
            let _ = opus.encode(&pcm, &mut out).unwrap();
        }

        let iters = 1000;
        let t0 = Instant::now();
        let mut last_len = 0;
        for _ in 0..iters {
            last_len = opus.encode(&pcm, &mut out).unwrap();
        }
        let us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;
        let budget_us = (frame_ms * 1000) as f64;
        let c1 = us / budget_us * 100.0;
        println!(
            "{:<34} {:>10.1} {:>9.2}% {:>9.2}%  (pkt={} B)",
            format!("48kHz direct {frame_ms}ms LowDelay CBR"),
            us,
            c1,
            c1 / 4.0,
            last_len
        );

        // Now test 44.1 kHz -> 48 kHz with rubato FftFixedIn + Opus
        let chunk_in = if frame_ms == 5 { 221 } else { 441 };
        let mut resampler =
            rubato::FftFixedIn::<f32>::new(44_100, 48_000, chunk_in, 2, 2).expect("resampler");
        let in_bufs = vec![vec![0.1f32; chunk_in]; 2];
        let mut out_bufs = resampler.output_buffer_allocate(true);
        let mut accum: Vec<i16> = Vec::with_capacity(samples_48k * 4);

        let iters_r = 400;
        let t1 = Instant::now();
        let mut encoded_pkts = 0usize;
        for _ in 0..iters_r {
            let (_in_n, out_n) = resampler
                .process_into_buffer(&in_bufs, &mut out_bufs, None)
                .unwrap();
            for i in 0..out_n {
                accum.push((out_bufs[0][i] * i16::MAX as f32) as i16);
                accum.push((out_bufs[1][i] * i16::MAX as f32) as i16);
            }
            while accum.len() >= samples_48k * 2 {
                let _ = opus.encode(&accum[..samples_48k * 2], &mut out).unwrap();
                accum.drain(..samples_48k * 2);
                encoded_pkts += 1;
            }
        }
        let total_us = t1.elapsed().as_secs_f64() * 1e6;
        let us_per_pkt = total_us / encoded_pkts.max(1) as f64;
        let c1_r = us_per_pkt / budget_us * 100.0;
        println!(
            "{:<34} {:>10.1} {:>9.2}% {:>9.2}%  (pkts={})",
            format!("44.1k->48k rubato+{frame_ms}ms Opus"),
            us_per_pkt,
            c1_r,
            c1_r / 4.0,
            encoded_pkts
        );
    }
}

fn main() {
    bench_fec();
    #[cfg(feature = "device")]
    bench_audio();
}
