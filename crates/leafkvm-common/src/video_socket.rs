// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::os::fd::{FromRawFd as _, OwnedFd, RawFd};

use crate::pixel_format::PixelFormat;
use crate::ColorInfo;
use sendfd::{RecvWithFd as _, SendWithFd as _};
use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, Serialize, Deserialize)]
pub struct VideoFrameInfo {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// First-plane byte stride, including padding. Chroma follows stride*height.
    pub stride: u32,
    pub buffer_len: u64,
    pub frame_ts: i64,
    pub sent_ts: std::time::SystemTime,
    /// Colour signalling of the source, so the compositor can pick the right
    /// preview color conversion (and any other consumer the right CSC).
    pub color: ColorInfo,
}

pub async fn recv_video_frame(
    socket: &tokio::net::UnixDatagram,
) -> Result<(VideoFrameInfo, OwnedFd), std::io::Error> {
    let mut buf = vec![0; 100];
    let mut fd = -1;

    loop {
        socket.readable().await?;
        let recv = socket.recv_with_fd(&mut buf, std::slice::from_mut(&mut fd));

        match recv {
            Ok((data_len, fd_len)) => {
                if fd_len != 1 || data_len >= buf.len() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "Invalid data received",
                    ));
                }

                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                let video_info: VideoFrameInfo = postcard::from_bytes(&buf[..data_len])
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

                return Ok((video_info, fd));
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(e) => {
                return Err(e);
            }
        }
    }
}

pub fn try_recv_video_frame(
    socket: &tokio::net::UnixDatagram,
) -> Result<Option<(VideoFrameInfo, OwnedFd)>, std::io::Error> {
    let mut buf = vec![0; 100];
    let mut fd = -1;

    match socket.recv_with_fd(&mut buf, std::slice::from_mut(&mut fd)) {
        Ok((data_len, fd_len)) => {
            if fd_len != 1 || data_len >= buf.len() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Invalid data received",
                ));
            }

            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let video_info: VideoFrameInfo = postcard::from_bytes(&buf[..data_len])
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

            Ok(Some((video_info, fd)))
        }
        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e),
    }
}

/// Non-blocking send for synchronous producer loops. Returns `Ok(false)`
/// when the receiver's socket buffer is full — the caller should drop the
/// frame rather than stall its capture cadence.
pub fn try_send_video_frame(
    socket: &std::os::unix::net::UnixDatagram,
    video_info: &VideoFrameInfo,
    fd: RawFd,
) -> Result<bool, std::io::Error> {
    let buf = postcard::to_allocvec(video_info)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    if buf.len() >= 100 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Video frame info too large",
        ));
    }

    match socket.send_with_fd(&buf, &[fd]) {
        Ok(_) => Ok(true),
        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
        Err(e) => Err(e),
    }
}
