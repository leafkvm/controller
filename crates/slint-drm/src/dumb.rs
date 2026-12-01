// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use std::{
    cell::RefCell,
    ops::{Deref, DerefMut},
    os::fd::{AsFd, FromRawFd, OwnedFd},
};

use drm::{
    buffer::{Buffer, DrmFourcc, PlanarBuffer},
    control::{connector, dumbbuffer::DumbMapping, FbCmd2Flags},
};
use i_slint_core::platform::PlatformError;

use super::drm::DrmOutput;

pub struct DumbBufferDisplay {
    pub drm_output: DrmOutput,
    pub back_buffer: RefCell<DumbBuffer>,
    pub front_buffer: RefCell<DumbBuffer>,
    pub in_flight_buffer: RefCell<DumbBuffer>,
}

impl DumbBufferDisplay {
    pub fn new(format: DrmFourcc, bpp: u32) -> Result<Self, PlatformError> {
        let drm_output = DrmOutput::new()?;

        let back_buffer = DumbBuffer::allocate_with_format(
            &drm_output.drm_device,
            drm_output.size(),
            format,
            bpp,
        )?
        .into();

        let front_buffer = DumbBuffer::allocate_with_format(
            &drm_output.drm_device,
            drm_output.size(),
            format,
            bpp,
        )?
        .into();

        let in_flight_buffer = DumbBuffer::allocate_with_format(
            &drm_output.drm_device,
            drm_output.size(),
            format,
            bpp,
        )?
        .into();

        Ok(Self {
            drm_output,
            back_buffer,
            front_buffer,
            in_flight_buffer,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        self.drm_output.size()
    }

    pub fn connector(&self) -> &connector::Info {
        &self.drm_output.connector
    }

    pub fn present(&mut self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.drm_output.wait_for_page_flip();

        self.back_buffer.swap(&mut self.front_buffer);
        self.front_buffer.swap(&mut self.in_flight_buffer);

        // std::mem::swap(&mut self.front_buffer, &mut self.back_buffer);
        // TODO: dirty framebuffer
        self.drm_output.present(
            self.in_flight_buffer.borrow().buffer_handle,
            self.in_flight_buffer.borrow().fb_handle,
        )?;
        Ok(())
    }
}

pub struct DumbBufferInner {
    buffer_handle: drm::control::dumbbuffer::DumbBuffer,
    format: drm::buffer::DrmFourcc,
}

pub struct DumbBuffer {
    fb_handle: drm::control::framebuffer::Handle,
    fd: OwnedFd,
    inner: DumbBufferInner,
}

impl Deref for DumbBuffer {
    type Target = DumbBufferInner;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for DumbBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl PlanarBuffer for DumbBufferInner {
    fn size(&self) -> (u32, u32) {
        self.buffer_handle.size()
    }

    fn pitches(&self) -> [u32; 4] {
        [self.buffer_handle.pitch(), 0, 0, 0]
    }

    fn format(&self) -> DrmFourcc {
        self.format
    }

    fn handles(&self) -> [Option<drm::buffer::Handle>; 4] {
        [Some(self.buffer_handle.handle()), None, None, None]
    }

    fn modifier(&self) -> Option<drm::buffer::DrmModifier> {
        Some(drm::buffer::DrmModifier::Linear)
    }

    fn offsets(&self) -> [u32; 4] {
        [0, 0, 0, 0]
    }
}

impl AsFd for DumbBuffer {
    fn as_fd(&self) -> std::os::unix::prelude::BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl DumbBuffer {
    pub fn as_mapping(
        &mut self,
        device: &impl drm::control::Device,
    ) -> std::io::Result<DumbMapping<'_>> {
        device.map_dumb_buffer(&mut self.buffer_handle)
    }

    pub fn pitch(&self) -> u32 {
        self.buffer_handle.pitch()
    }

    pub fn len(&self) -> usize {
        self.buffer_handle.size().1 as usize * self.pitch() as usize
    }

    pub fn allocate_with_format(
        device: &impl drm::control::Device,
        (width, height): (u32, u32),
        format: drm::buffer::DrmFourcc,
        bpp: u32,
    ) -> Result<Self, PlatformError> {
        let buffer_handle = device
            .create_dumb_buffer((width, height), format, bpp)
            .map_err(|e| {
                format!(
                    "Error creating dumb buffer ({}/{}): {} for format {format}",
                    width, height, e
                )
            })?;

        let inner = DumbBufferInner {
            buffer_handle,
            format,
        };

        let fb_handle = device
            .add_planar_framebuffer(&inner, FbCmd2Flags::MODIFIERS)
            .map_err(|e| {
                format!("Error creating framebuffer for dumb buffer for format {format}: {e}")
            })?;
        let fd = drm_ffi::gem::handle_to_fd(device.as_fd(), buffer_handle.handle().into(), 0)
            .map_err(|e| PlatformError::Other(e.to_string()))?;

        Ok(Self {
            inner,
            fb_handle,
            fd: unsafe { OwnedFd::from_raw_fd(fd.fd) },
        })
    }
}
