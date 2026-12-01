// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: GPL-3.0-only

//! Scale without CSC, then convert only the small preview on the CPU.
//! In particular, RGA2's missing BT.709-full Y2R mode never participates.
use std::os::fd::BorrowedFd;

use leafkvm_common::{
    pixel_format::PixelFormat, video_socket::VideoFrameInfo, ColorInfo, ColorRange, ColorSpace,
};
use rk_rga::{move_image, BorrowedRgaBuffer, Format, ImRect, OwnedRgaBuffer};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Default)]
pub(crate) struct VideoPreview {
    scratch: Option<OwnedRgaBuffer>,
    converter: Option<ColorConverter>,
}

impl VideoPreview {
    pub fn render(
        &mut self,
        info: VideoFrameInfo,
        fd: BorrowedFd<'_>,
        src_rect: ImRect,
        dst: &mut OwnedRgaBuffer,
        dst_rect: ImRect,
        dst_format: PixelFormat,
    ) -> Result<()> {
        let pixel_bytes = info.format.plane_pixel_bytes();
        if info.stride < info.width * pixel_bytes
            || info.stride % pixel_bytes != 0
            || info.format.buffer_size(info.stride, info.height) > info.buffer_len
        {
            return Err("invalid preview stride or allocation size".into());
        }
        // librga has no packed YUV444 identifier. Treat its Y,U,V bytes as
        // three independent channels for this same-format scale ONLY. There
        // is no CSC on this RGB-to-RGB operation; CPU still interprets Y,U,V.
        let scale_format: Format = if info.format == PixelFormat::YUV444 {
            Format::RK_FORMAT_RGB_888
        } else {
            info.format.try_into()?
        };
        let src = BorrowedRgaBuffer::new_stride(
            fd,
            info.buffer_len.try_into()?,
            info.width,
            info.height,
            scale_format,
            info.stride / pixel_bytes,
            info.height,
        )?;
        // Even dimensions satisfy subsampled YUV alignment. Padding the
        // allocation to 16 pixels also satisfies the RGA RGB stride constraint.
        let width = dst_rect.width.next_multiple_of(2);
        let height = dst_rect.height.next_multiple_of(2);
        let alloc_width = width.next_multiple_of(16);
        if self.scratch.as_ref().is_none_or(|b| {
            b.width() != alloc_width || b.height() != height || b.format() != scale_format
        }) {
            self.scratch = Some(OwnedRgaBuffer::new(alloc_width, height, scale_format)?);
        }
        let scratch = self.scratch.as_mut().unwrap();
        move_image(
            (&src, src_rect),
            (
                scratch,
                ImRect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
            ),
        )?;
        if self
            .converter
            .as_ref()
            .is_none_or(|c| c.color != info.color)
        {
            self.converter = Some(ColorConverter::new(info.color));
        }
        let converter = self.converter.as_ref().unwrap();
        let stride = scratch.wstride() as usize * pixel_bytes as usize;
        let plane_height = scratch.height() as usize;
        let out_stride = dst.wstride() as usize * dst_format.channels() as usize;
        let out_channels = dst_format.channels() as usize;
        if !dst_format.is_rgb() {
            return Err("preview output must be RGB".into());
        }
        let input = scratch.dma_buffer().read();
        // Preserve the destination outside the preview rectangle.
        let mut output = dst.dma_buffer_mut().read_write();
        for y in 0..dst_rect.height as usize {
            let sy = y * height as usize / dst_rect.height as usize;
            let row = (dst_rect.y as usize + y) * out_stride + dst_rect.x as usize * out_channels;
            for x in 0..dst_rect.width as usize {
                let sx = x * width as usize / dst_rect.width as usize;
                let samples = read_pixel(&input, info.format, stride, plane_height, sx, sy);
                let rgb = converter.convert(samples, info.format.is_rgb());
                let pixel = &mut output[row + x * out_channels..][..out_channels];
                match dst_format {
                    PixelFormat::BGR888 | PixelFormat::ABGR8888 => pixel[..3].copy_from_slice(&rgb),
                    _ => pixel[..3].copy_from_slice(&[rgb[2], rgb[1], rgb[0]]),
                }
                if out_channels == 4 {
                    pixel[3] = 255;
                }
            }
        }
        Ok(())
    }
}

fn read_pixel(
    src: &[u8],
    format: PixelFormat,
    stride: usize,
    height: usize,
    x: usize,
    y: usize,
) -> [u8; 3] {
    use PixelFormat::*;
    let row = y * stride;
    match format {
        RGB888 => {
            let p = row + x * 3;
            [src[p + 2], src[p + 1], src[p]]
        }
        BGR888 | YUV444 => {
            let p = row + x * 3;
            [src[p], src[p + 1], src[p + 2]]
        }
        ARGB8888 | XRGB8888 => {
            let p = row + x * 4;
            [src[p + 2], src[p + 1], src[p]]
        }
        ABGR8888 => {
            let p = row + x * 4;
            [src[p], src[p + 1], src[p + 2]]
        }
        NV12 | NV16 => {
            let cy = if format == NV12 { y / 2 } else { y };
            let p = stride * height + cy * stride + (x & !1);
            [src[row + x], src[p], src[p + 1]]
        }
        GREY => [src[row + x], 128, 128],
        YUYV | YVYU | UYVY | VYUY => {
            let p = row + (x & !1) * 2;
            match format {
                YUYV => [src[p + (x % 2) * 2], src[p + 1], src[p + 3]],
                YVYU => [src[p + (x % 2) * 2], src[p + 3], src[p + 1]],
                UYVY => [src[p + 1 + (x % 2) * 2], src[p], src[p + 2]],
                _ => [src[p + 1 + (x % 2) * 2], src[p + 2], src[p]],
            }
        }
    }
}

struct ColorConverter {
    color: ColorInfo,
    kr: f32,
    kb: f32,
    gamut: Option<[[f32; 3]; 3]>,
    decode: Vec<f32>,
    encode: Vec<f32>,
}

impl ColorConverter {
    fn new(color: ColorInfo) -> Self {
        let (kr, kb, gamut) = match color.space {
            ColorSpace::Bt709 => (0.2126, 0.0722, None),
            // D65 SMPTE-C / EBU primaries to Rec.709, in linear light.
            ColorSpace::Bt601_525 => (
                0.299,
                0.114,
                Some([
                    [0.939542, 0.050181, 0.010277],
                    [0.017772, 0.965793, 0.016435],
                    [-0.001622, -0.004371, 1.005993],
                ]),
            ),
            ColorSpace::Bt601_625 => (
                0.299,
                0.114,
                Some([
                    [1.044043, -0.044043, 0.0],
                    [0.0, 1.0, 0.0],
                    [0.0, 0.011793, 0.988207],
                ]),
            ),
            ColorSpace::Bt2020Ncl => (
                0.2627,
                0.0593,
                Some([
                    [1.660491, -0.587641, -0.072850],
                    [-0.124550, 1.132900, -0.008349],
                    [-0.018151, -0.100579, 1.118730],
                ]),
            ),
        };
        // SDR BT.601/709/2020 use effectively the same OETF at 8 bits.
        // Keep Rec.709 code values for the local panel; map wider primaries
        // in linear light and clip to its gamut. No HDR tone mapping.
        // YUV-to-RGB can produce values outside the RGB gamut, including
        // after subsampled scaling. Cover every 8-bit YUV code before the
        // gamut matrix; clipping these values here changes other channels.
        let decode = (0..=8192)
            .map(|i| {
                let v = i as f32 / 2048.0 - 1.5;
                if v < 0.081 {
                    v / 4.5
                } else {
                    ((v + 0.099) / 1.099).powf(1.0 / 0.45)
                }
            })
            .collect();
        let encode = (0..=4096)
            .map(|i| {
                let v = i as f32 / 4096.0;
                if v < 0.018 {
                    4.5 * v
                } else {
                    1.099 * v.powf(0.45) - 0.099
                }
            })
            .collect();
        Self {
            color,
            kr,
            kb,
            gamut,
            decode,
            encode,
        }
    }

    fn convert(&self, pixel: [u8; 3], rgb: bool) -> [u8; 3] {
        let full = self.color.range == ColorRange::Full;
        let offset = if full { 0.0 } else { 16.0 };
        let scale = if full { 255.0 } else { 219.0 };
        let mut values = if rgb {
            pixel.map(|v| (v as f32 - offset) / scale)
        } else {
            let y = (pixel[0] as f32 - offset) / scale;
            let cs = if full { 255.0 } else { 224.0 };
            let u = (pixel[1] as f32 - 128.0) / cs;
            let v = (pixel[2] as f32 - 128.0) / cs;
            let kg = 1.0 - self.kr - self.kb;
            [
                y + 2.0 * (1.0 - self.kr) * v,
                y - 2.0 * self.kb * (1.0 - self.kb) / kg * u
                    - 2.0 * self.kr * (1.0 - self.kr) / kg * v,
                y + 2.0 * (1.0 - self.kb) * u,
            ]
        };
        if let Some(matrix) = self.gamut {
            let linear = values.map(|v| lookup(&self.decode, (v + 1.5) * 2048.0));
            values = matrix.map(|row| {
                let v = row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2];
                lookup(&self.encode, v * 4096.0)
            });
        }
        values.map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8)
    }
}

fn lookup(table: &[f32], index: f32) -> f32 {
    let index = index.clamp(0.0, (table.len() - 1) as f32);
    let i = index as usize;
    let a = table[i];
    let b = table[(i + 1).min(table.len() - 1)];
    a + (b - a) * (index - i as f32)
}
