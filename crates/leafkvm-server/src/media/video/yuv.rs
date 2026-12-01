// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixed-point YCbCr -> RGB conversion matrix for PNG screenshots.

use leafkvm_common::{ColorInfo, ColorRange, ColorSpace};

/// YCbCr -> RGB in 16.16 fixed point, range expansion folded in.
pub(super) struct YuvMatrix {
    y_off: i32,
    y_mul: i32,
    r_cr: i32,
    g_cb: i32,
    g_cr: i32,
    b_cb: i32,
}

impl YuvMatrix {
    pub(super) fn new(color: ColorInfo) -> Self {
        let (kr, kb) = match color.space {
            ColorSpace::Bt709 => (0.2126, 0.0722),
            ColorSpace::Bt601_625 | ColorSpace::Bt601_525 => (0.299, 0.114),
            ColorSpace::Bt2020Ncl => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let (y_off, y_scale, c_scale) = match color.range {
            ColorRange::Limited => (16, 255.0 / 219.0, 255.0 / 224.0),
            ColorRange::Full => (0, 1.0, 1.0),
        };
        let fixed = |v: f64| (v * 65536.0).round() as i32;
        Self {
            y_off,
            y_mul: fixed(y_scale),
            r_cr: fixed(2.0 * (1.0 - kr) * c_scale),
            g_cb: fixed(2.0 * kb * (1.0 - kb) / kg * c_scale),
            g_cr: fixed(2.0 * kr * (1.0 - kr) / kg * c_scale),
            b_cb: fixed(2.0 * (1.0 - kb) * c_scale),
        }
    }

    pub(super) fn rgb(&self, y: u8, cb: u8, cr: u8) -> [u8; 3] {
        let y = (i32::from(y) - self.y_off) * self.y_mul + (1 << 15);
        let cb = i32::from(cb) - 128;
        let cr = i32::from(cr) - 128;
        let clamp = |v: i32| (v >> 16).clamp(0, 255) as u8;
        [
            clamp(y + self.r_cr * cr),
            clamp(y - self.g_cb * cb - self.g_cr * cr),
            clamp(y + self.b_cb * cb),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv_matrix_endpoints() {
        let limited = YuvMatrix::new(ColorInfo {
            range: ColorRange::Limited,
            space: ColorSpace::Bt709,
        });
        assert_eq!(limited.rgb(16, 128, 128), [0, 0, 0]);
        assert_eq!(limited.rgb(235, 128, 128), [255, 255, 255]);
        // BT.709 limited 75 % red: Y 51, Cb 109, Cr 212 -> ~(191, 0, 0).
        let [r, g, b] = limited.rgb(51, 109, 212);
        assert!((189..=193).contains(&r) && g <= 2 && b <= 2, "{r} {g} {b}");

        let full = YuvMatrix::new(ColorInfo {
            range: ColorRange::Full,
            space: ColorSpace::Bt601_625,
        });
        assert_eq!(full.rgb(0, 128, 128), [0, 0, 0]);
        assert_eq!(full.rgb(255, 128, 128), [255, 255, 255]);
    }
}
