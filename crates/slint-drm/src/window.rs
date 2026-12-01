// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: GPL-3.0-only

use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
};

use i_slint_core::{
    api::{PhysicalSize, PlatformError},
    platform::WindowEvent,
    window::WindowAdapter,
};
use leafkvm_common::pixel_format::PixelFormat;
use rk_rga::{imfill_background, OwnedRgaBuffer};
use slint::platform::software_renderer::{
    PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer, TargetPixel,
};

pub struct SlintWindow {
    pub window: i_slint_core::api::Window,
    pub renderer: SoftwareRenderer,
    pub needs_redraw: Cell<bool>,
    pub size: Cell<PhysicalSize>,
    pub buf: Arc<Mutex<OwnedRgaBuffer>>,
    pub pixel_format: PixelFormat,
}

impl WindowAdapter for SlintWindow {
    fn window(&self) -> &i_slint_core::api::Window {
        &self.window
    }

    fn size(&self) -> i_slint_core::api::PhysicalSize {
        self.size.get()
    }

    fn renderer(&self) -> &dyn i_slint_core::renderer::Renderer {
        &self.renderer
    }

    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        if visible {
            if let Some(scale_factor) = std::env::var("SLINT_SCALE_FACTOR")
                .ok()
                .and_then(|sf| sf.parse().ok())
            {
                self.window
                    .try_dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor })?;
            }
        }
        Ok(())
    }

    fn set_size(&self, size: i_slint_core::api::WindowSize) {
        let sf = self.window.scale_factor();
        let physical = size.to_physical(sf);
        self.size.set(physical);
        self.window.dispatch_event(WindowEvent::Resized {
            size: size.to_logical(sf),
        });
        // renew RgaBuffer
        let buf = OwnedRgaBuffer::new(
            physical.width,
            physical.height,
            self.pixel_format.try_into().unwrap(),
        )
        .unwrap();

        *self.buf.lock().unwrap() = buf;

        self.clear_buffer();
        self.discard_partial_render_cache();
    }

    fn request_redraw(&self) {
        self.needs_redraw.set(true);
    }
}

impl SlintWindow {
    fn clear_buffer(&self) {
        let mut buf = self.buf.lock().unwrap();
        // Fully transparent, like `TargetPixel::background()`: untouched
        // areas let the video layer through.
        imfill_background(&mut buf, 0x00000000u32).unwrap();
    }

    /// Throw away the software renderer's partial-rendering cache.
    ///
    /// The renderer keeps only the dirty region up to date and assumes the rest
    /// of the buffer still holds the previous frame. That assumption breaks
    /// whenever `set_size` swaps in a freshly allocated (and cleared) buffer, so
    /// the next frame has to repaint everything. Re-setting the repaint buffer
    /// type is the public way to drop that cache; it only does so when the value
    /// changes, hence the round trip through `NewBuffer`.
    fn discard_partial_render_cache(&self) {
        self.renderer
            .set_repaint_buffer_type(RepaintBufferType::NewBuffer);
        self.renderer
            .set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
    }

    /// Rasterise the window into the RGA buffer with Slint's built-in software
    /// renderer, then hand the buffer over to the device (RGA reads it next).
    pub fn render(&self) -> Result<(), PlatformError> {
        let format = self.pixel_format;
        let mut buf = self.buf.lock().unwrap();
        // `OwnedRgaBuffer::new` allocates with `wstride == width`, but read it
        // back rather than assuming: this is the distance between two lines in
        // pixels, which is what `SoftwareRenderer::render` wants.
        let pixel_stride = buf.wstride() as usize;
        let dma = buf.dma_buffer_mut();
        if !matches!(format, PixelFormat::ABGR8888 | PixelFormat::ARGB8888) {
            return Err(PlatformError::Other(format!(
                "Unsupported pixel format {format:?} for the software renderer"
            )));
        }
        let mut access = dma.read_write();
        let bytes = &mut *access;

        match format {
            PixelFormat::ABGR8888 => {
                let pixels: &mut [TargetPixelAbgr8888] = bytemuck::cast_slice_mut(bytes);
                self.renderer.render(pixels, pixel_stride);
            }
            PixelFormat::ARGB8888 => {
                let pixels: &mut [TargetPixelArgb8888] = bytemuck::cast_slice_mut(bytes);
                self.renderer.render(pixels, pixel_stride);
            }
            _ => unreachable!("pixel format checked before beginning CPU access"),
        }

        Ok(())
    }

    pub fn new(size: PhysicalSize, format: PixelFormat) -> Result<Rc<Self>, PlatformError> {
        let buf = OwnedRgaBuffer::new(size.width, size.height, format.try_into().unwrap()).unwrap();
        let buf = Arc::new(Mutex::new(buf));

        // The RGA buffer lives as long as the window and is never swapped out
        // behind the renderer's back (`set_size` drops the cache explicitly), so
        // the renderer may repaint just the dirty region every frame.
        let renderer =
            SoftwareRenderer::new_with_repaint_buffer_type(RepaintBufferType::ReusedBuffer);

        let ret = Rc::<SlintWindow>::new_cyclic(|self_weak| SlintWindow {
            window: i_slint_core::api::Window::new(self_weak.clone()),
            renderer,
            needs_redraw: Cell::new(false),
            size: Cell::new(size),
            buf,
            pixel_format: format,
        });
        ret.clear_buffer();
        Ok(ret)
    }
}

/// Software-renderer target pixel for [`PixelFormat::ARGB8888`]: a
/// little-endian `u32` of `A << 24 | R << 16 | G << 8 | B`.
#[repr(transparent)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct TargetPixelArgb8888(u32);

/// Software-renderer target pixel for [`PixelFormat::ABGR8888`]: a
/// little-endian `u32` of `A << 24 | B << 16 | G << 8 | R`.
#[repr(transparent)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct TargetPixelAbgr8888(u32);

impl From<TargetPixelArgb8888> for PremultipliedRgbaColor {
    #[inline]
    fn from(pixel: TargetPixelArgb8888) -> Self {
        let v = pixel.0;
        PremultipliedRgbaColor {
            red: (v >> 16) as u8,
            green: (v >> 8) as u8,
            blue: v as u8,
            alpha: (v >> 24) as u8,
        }
    }
}

impl From<PremultipliedRgbaColor> for TargetPixelArgb8888 {
    #[inline]
    fn from(pixel: PremultipliedRgbaColor) -> Self {
        Self(
            ((pixel.alpha as u32) << 24)
                | ((pixel.red as u32) << 16)
                | ((pixel.green as u32) << 8)
                | (pixel.blue as u32),
        )
    }
}

impl From<TargetPixelAbgr8888> for PremultipliedRgbaColor {
    #[inline]
    fn from(pixel: TargetPixelAbgr8888) -> Self {
        let v = pixel.0;
        PremultipliedRgbaColor {
            red: v as u8,
            green: (v >> 8) as u8,
            blue: (v >> 16) as u8,
            alpha: (v >> 24) as u8,
        }
    }
}

impl From<PremultipliedRgbaColor> for TargetPixelAbgr8888 {
    #[inline]
    fn from(pixel: PremultipliedRgbaColor) -> Self {
        Self(
            ((pixel.alpha as u32) << 24)
                | ((pixel.blue as u32) << 16)
                | ((pixel.green as u32) << 8)
                | (pixel.red as u32),
        )
    }
}

impl TargetPixel for TargetPixelArgb8888 {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let mut x = PremultipliedRgbaColor::from(*self);
        x.blend(color);
        *self = x.into();
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(0xff000000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    /// Fully transparent, so the areas the UI leaves untouched keep letting the
    /// video layer through when `backend.rs` composites the two.
    fn background() -> Self {
        Self(0)
    }
}

impl TargetPixel for TargetPixelAbgr8888 {
    fn blend(&mut self, color: PremultipliedRgbaColor) {
        let mut x = PremultipliedRgbaColor::from(*self);
        x.blend(color);
        *self = x.into();
    }

    fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(0xff000000 | ((b as u32) << 16) | ((g as u32) << 8) | (r as u32))
    }

    /// See [`TargetPixelArgb8888::background`].
    fn background() -> Self {
        Self(0)
    }
}
