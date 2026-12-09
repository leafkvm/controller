// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure-Rust GF(2^8) (polynomial 0x11d) Reed-Solomon encoder with AArch64 NEON
//! `vqtbl1q_u8` split-nibble table acceleration.
//!
//! Extracts the exact systematic parity generator matrix from `fec_rs::ReedSolomon`
//! once per `(data_shards, parity_shards)` pair, guaranteeing byte-for-byte
//! compatibility with Moonlight (`moonlight-common-c` / `nanors`) while running
//! ~5.4x faster than scalar `fec-rs` on Cortex-A53.

use fec_rs::ReedSolomon;

/// GF(2^8) multiplication with primitive polynomial 0x11d (x^8 + x^4 + x^3 + x^2 + 1).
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

pub(crate) struct FastReedSolomon {
    data_shards: usize,
    parity_shards: usize,
    /// Flattened `[parity][data]` -> `(lo_table, hi_table)` for 4-bit nibble lookup.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    tables: Vec<([u8; 16], [u8; 16])>,
    /// Raw GF(2^8) coefficients `[parity][data]`.
    coeffs: Vec<u8>,
}

impl FastReedSolomon {
    pub(crate) fn new(data_shards: usize, parity_shards: usize) -> Result<Self, String> {
        let rs = ReedSolomon::new(data_shards, parity_shards)
            .map_err(|e| format!("ReedSolomon::new({data_shards}, {parity_shards}) failed: {e}"))?;
        let total = data_shards + parity_shards;
        let mut coeffs = vec![0u8; parity_shards * data_shards];

        // Extract exact systematic parity matrix by encoding 1-byte basis vectors.
        for d in 0..data_shards {
            let mut buf = vec![[0u8; 1]; total];
            buf[d][0] = 1;
            let mut slices: Vec<&mut [u8]> = buf.iter_mut().map(|s| s.as_mut_slice()).collect();
            rs.encode(&mut slices)
                .map_err(|e| format!("ReedSolomon basis encode failed: {e}"))?;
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

        Ok(Self {
            data_shards,
            parity_shards,
            tables,
            coeffs,
        })
    }

    pub(crate) fn encode<T: AsMut<[u8]>>(&self, shards: &mut [T]) {
        debug_assert_eq!(shards.len(), self.data_shards + self.parity_shards);
        let (data, parity) = shards.split_at_mut(self.data_shards);

        for (p_idx, p_shard_t) in parity.iter_mut().enumerate() {
            let p_shard = p_shard_t.as_mut();
            p_shard.fill(0);
            for (d_idx, d_shard_t) in data.iter_mut().enumerate() {
                let d_shard = d_shard_t.as_mut();
                let idx = p_idx * self.data_shards + d_idx;
                let coeff = self.coeffs[idx];
                if coeff == 0 {
                    continue;
                }
                if coeff == 1 {
                    xor_slice(p_shard, d_shard);
                    continue;
                }
                #[cfg(target_arch = "aarch64")]
                {
                    let (lo_tbl, hi_tbl) = &self.tables[idx];
                    // SAFETY: NEON is mandatory on all AArch64 targets.
                    unsafe {
                        gf_mul_add_neon(p_shard, d_shard, lo_tbl, hi_tbl);
                    }
                }
                #[cfg(not(target_arch = "aarch64"))]
                {
                    for (dst, &src) in p_shard.iter_mut().zip(d_shard.iter()) {
                        *dst ^= gf_mul(coeff, src);
                    }
                }
            }
        }
    }
}

#[inline]
fn xor_slice(dst: &mut [u8], src: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let len = dst.len().min(src.len());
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
    let len = dst.len().min(src.len());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_fec_rs_byte_for_byte() {
        for (k, m) in [(4usize, 2usize), (15, 3), (46, 10)] {
            let ref_rs = ReedSolomon::new(k, m).unwrap();
            let fast_rs = FastReedSolomon::new(k, m).unwrap();
            let mut a: Vec<Vec<u8>> = (0..k + m)
                .map(|s| {
                    if s < k {
                        (0..1392)
                            .map(|i| ((s * 97 + i * 31 + 13) & 0xff) as u8)
                            .collect()
                    } else {
                        vec![0u8; 1392]
                    }
                })
                .collect();
            let mut b = a.clone();

            let mut sa: Vec<&mut [u8]> = a.iter_mut().map(|v| v.as_mut_slice()).collect();
            ref_rs.encode(&mut sa).unwrap();

            let mut sb: Vec<&mut [u8]> = b.iter_mut().map(|v| v.as_mut_slice()).collect();
            fast_rs.encode(&mut sb);

            assert_eq!(a, b);
        }
    }
}
