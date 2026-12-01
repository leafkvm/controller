// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::{fmt::Display, str::FromStr};

use serde::{Deserialize, Serialize};

#[repr(u8)]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
/// Unified pixel format to enable interop between different libraries.
/// The pixel format is in DRM notation ([31:0]).
pub enum PixelFormat {
    RGB888,
    BGR888,
    ARGB8888,
    ABGR8888,
    XRGB8888,

    YUYV,
    UYVY,
    YVYU,
    VYUY,

    GREY,
    NV12, // YUV420SP
    NV16, // YUV422SP
    /// Packed Y,U,V bytes (V4L2 YUV3), with no RGB interpretation.
    YUV444,
}

impl Display for PixelFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl PixelFormat {
    pub fn channels(&self) -> u32 {
        use PixelFormat::*;
        match self {
            YUYV | UYVY | YVYU | VYUY | NV12 | NV16 => 2,
            RGB888 | BGR888 | YUV444 => 3,
            ARGB8888 | ABGR8888 | XRGB8888 => 4,
            GREY => 1,
        }
    }

    pub fn bpp(&self) -> u32 {
        if *self == PixelFormat::NV12 {
            12
        } else {
            self.channels() * 8
        }
    }

    pub fn is_rgb(self) -> bool {
        matches!(
            self,
            Self::RGB888 | Self::BGR888 | Self::ARGB8888 | Self::ABGR8888 | Self::XRGB8888
        )
    }

    /// Bytes per pixel in the first plane (RGA strides are in pixels).
    pub fn plane_pixel_bytes(self) -> u32 {
        match self {
            Self::NV12 | Self::NV16 | Self::GREY => 1,
            _ => self.channels(),
        }
    }

    pub fn buffer_size(self, stride: u32, height: u32) -> u64 {
        let luma = u64::from(stride) * u64::from(height);
        match self {
            Self::NV12 => luma + u64::from(stride) * u64::from(height.div_ceil(2)),
            Self::NV16 => luma * 2,
            _ => luma,
        }
    }

    pub fn depth(&self) -> u32 {
        match self {
            Self::XRGB8888 => 24,
            _ => self.bpp(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FormatConversionError {
    #[error("Invalid pixel format")]
    InvalidFormat,
    #[error("Conversion not supported")]
    NotSupported,
}

impl FromStr for PixelFormat {
    type Err = FormatConversionError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        use PixelFormat::*;
        let pixel = match s.to_lowercase().as_str() {
            "yuyv" => YUYV,
            "uyvy" => UYVY,
            "yvyu" => YVYU,
            "vyuy" => VYUY,
            "rgb888" => RGB888,
            "bgr888" => BGR888,
            "argb8888" => ARGB8888,
            "abgr8888" => ABGR8888,
            "xrgb8888" => XRGB8888,
            "grey" => GREY,
            "nv12" => NV12,
            "nv16" => NV16,
            "yuv444" => YUV444,
            _ => return Err(FormatConversionError::InvalidFormat),
        };

        Ok(pixel)
    }
}

#[cfg(feature = "drm")]
impl TryFrom<PixelFormat> for drm::buffer::DrmFourcc {
    type Error = FormatConversionError;
    fn try_from(val: PixelFormat) -> Result<Self, Self::Error> {
        use drm::buffer::DrmFourcc;
        use PixelFormat::*;
        match val {
            RGB888 => Ok(DrmFourcc::Rgb888),
            BGR888 => Ok(DrmFourcc::Bgr888),
            ARGB8888 => Ok(DrmFourcc::Argb8888),
            ABGR8888 => Ok(DrmFourcc::Abgr8888),
            XRGB8888 => Ok(DrmFourcc::Xrgb8888),
            _ => Err(FormatConversionError::NotSupported),
        }
    }
}

#[cfg(feature = "drm")]
impl TryFrom<drm::buffer::DrmFourcc> for PixelFormat {
    type Error = FormatConversionError;
    fn try_from(value: drm::buffer::DrmFourcc) -> Result<Self, Self::Error> {
        use drm::buffer::DrmFourcc;
        use PixelFormat::*;
        match value {
            DrmFourcc::Rgb888 => Ok(RGB888),
            DrmFourcc::Bgr888 => Ok(BGR888),
            DrmFourcc::Argb8888 => Ok(ARGB8888),
            DrmFourcc::Abgr8888 => Ok(ABGR8888),
            DrmFourcc::Xrgb8888 => Ok(XRGB8888),
            _ => Err(FormatConversionError::NotSupported),
        }
    }
}

#[cfg(feature = "rk-rga")]
impl TryFrom<PixelFormat> for rk_rga::Format {
    type Error = FormatConversionError;
    fn try_from(val: PixelFormat) -> Result<Self, Self::Error> {
        use rk_rga::Format::*;
        use PixelFormat::*;
        let res = match val {
            // RGB pixel order is reversed in RGA
            RGB888 => RK_FORMAT_BGR_888,
            BGR888 => RK_FORMAT_RGB_888,
            ARGB8888 => RK_FORMAT_BGRA_8888,
            ABGR8888 => RK_FORMAT_RGBA_8888,
            XRGB8888 => RK_FORMAT_BGRX_8888,

            // But YUV pixel order is the same
            YUYV => RK_FORMAT_YUYV_422,
            UYVY => RK_FORMAT_UYVY_422,
            YVYU => RK_FORMAT_YVYU_422,
            VYUY => RK_FORMAT_VYUY_422,
            GREY => RK_FORMAT_YCbCr_400,
            NV12 => RK_FORMAT_YCbCr_420_SP,
            NV16 => RK_FORMAT_YCbCr_422_SP,
            YUV444 => return Err(FormatConversionError::NotSupported),
        };
        Ok(res)
    }
}

#[cfg(feature = "rk-rga")]
impl TryFrom<rk_rga::Format> for PixelFormat {
    type Error = FormatConversionError;
    fn try_from(value: rk_rga::Format) -> Result<Self, Self::Error> {
        use rk_rga::Format::*;
        use PixelFormat::*;
        let res = match value {
            RK_FORMAT_BGR_888 => RGB888,
            RK_FORMAT_RGB_888 => BGR888,
            RK_FORMAT_BGRA_8888 => ARGB8888,
            RK_FORMAT_RGBA_8888 => ABGR8888,
            RK_FORMAT_BGRX_8888 => XRGB8888,

            RK_FORMAT_YUYV_422 => YUYV,
            RK_FORMAT_UYVY_422 => UYVY,
            RK_FORMAT_YVYU_422 => YVYU,
            RK_FORMAT_VYUY_422 => VYUY,
            RK_FORMAT_YCbCr_400 => GREY,
            RK_FORMAT_YCbCr_420_SP => NV12,
            RK_FORMAT_YCbCr_422_SP => NV16,

            _ => return Err(FormatConversionError::NotSupported),
        };
        Ok(res)
    }
}

#[cfg(feature = "rk-kmpp")]
impl TryFrom<PixelFormat> for rk_kmpp::types::FrameFormat {
    type Error = FormatConversionError;
    fn try_from(val: PixelFormat) -> Result<Self, Self::Error> {
        use rk_kmpp::types::FrameFormat;
        use PixelFormat::*;
        let res = match val {
            // MPP, like V4L2, names byte order rather than DRM words.
            RGB888 => FrameFormat::Bgr888,
            BGR888 => FrameFormat::Rgb888,
            ARGB8888 | XRGB8888 => FrameFormat::Bgra8888,
            ABGR8888 => FrameFormat::Rgba8888,
            YUV444 => FrameFormat::Yuv444Packed,

            YUYV => FrameFormat::Yuv422Yuyv,
            UYVY => FrameFormat::Yuv422Uyvy,
            YVYU => FrameFormat::Yuv422Yvyu,
            VYUY => FrameFormat::Yuv422Vyuy,
            GREY => FrameFormat::Yuv400,
            NV12 => FrameFormat::Yuv420Sp,
            NV16 => FrameFormat::Yuv422Sp,
        };
        Ok(res)
    }
}
