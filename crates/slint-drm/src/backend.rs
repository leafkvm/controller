// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use std::cell::RefCell;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use drm::buffer::PlanarBuffer;
use i_slint_core::animations::Instant;
use i_slint_core::api::PhysicalSize;
use i_slint_core::platform::PlatformError;
use i_slint_core::InternalToken;
use leafkvm_common::display::DisplaySettings;
use leafkvm_common::pixel_format::PixelFormat;
use leafkvm_common::video_socket::{recv_video_frame, try_recv_video_frame, VideoFrameInfo};
use leafkvm_common::{SpecialEvent, VideoPreviewConfig};
use log::{debug, error, info, trace, warn};
use rk_rga::{
    imcomposite, imfill_background, imrotate, AlphaBlendMode, BorrowedRgaBuffer, ImRect,
    OwnedRgaBuffer,
};
use slint::WindowSize;
use tokio::net::UnixDatagram;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::input::EvdevInputHandler;
use crate::window::SlintWindow;

use super::dumb::DumbBufferDisplay;

fn calculate_aspect_ratio_fit(
    source_width: u32,
    source_height: u32,
    target_width: u32,
    target_height: u32,
) -> f64 {
    // Avoid division by zero by checking for 0-sized sources or targets.
    // If either is zero, no meaningful resize can happen, so we return 1.0 (no change).
    if source_width == 0 || source_height == 0 || target_width == 0 || target_height == 0 {
        return 1.0;
    }

    // Calculate the ratio of target to source for both width and height.
    let width_ratio = target_width as f64 / source_width as f64;
    let height_ratio = target_height as f64 / source_height as f64;

    // Use the smaller of the two ratios. This ensures that the resized image
    // fits completely within the target buffer in both dimensions.
    // For example, if an image is scaled to fit the target width, but its new
    // height is still larger than the target height, it wouldn't fit.
    // Using the minimum of the two ratios prevents this.
    width_ratio.min(height_ratio)
}

#[derive(Clone)]
pub struct BackendProxy {
    quit_loop: Arc<AtomicBool>,
    user_event_channel: UnboundedSender<Box<dyn FnOnce() + Send>>,

    show_video: Arc<std::sync::Mutex<VideoPreviewConfig>>,
    video_input_socket_path: Option<PathBuf>,

    special_event_tx: tokio::sync::broadcast::Sender<SpecialEvent>,
    display_settings: tokio::sync::watch::Sender<DisplaySettings>,
    request_screenshot: tokio::sync::broadcast::Sender<std::path::PathBuf>,
    dpms_on_rx: tokio::sync::watch::Receiver<bool>,
}

impl BackendProxy {
    pub fn set_show_video(&self, config: VideoPreviewConfig) {
        *self.show_video.lock().unwrap() = config;
    }

    pub fn get_video_input_socket_path(&self) -> Option<&PathBuf> {
        self.video_input_socket_path.as_ref()
    }

    pub fn subscribe_special_event(&self) -> tokio::sync::broadcast::Receiver<SpecialEvent> {
        self.special_event_tx.subscribe()
    }

    pub fn get_display_settings_sender(&self) -> &tokio::sync::watch::Sender<DisplaySettings> {
        &self.display_settings
    }

    pub fn request_screenshot(&self, path: std::path::PathBuf) {
        let _ = self.request_screenshot.send(path);
    }

    /// Request an automatic wake and restart the dim/off countdown.
    /// The brightness daemon honors this only when wake-on-activity is enabled;
    /// real screen touches and physical button presses always wake the display.
    pub fn reset_screen_timeout(&self) {
        let _ = self.special_event_tx.send(SpecialEvent::ForceScreenOn);
    }
}

impl i_slint_core::platform::EventLoopProxy for BackendProxy {
    fn quit_event_loop(&self) -> Result<(), i_slint_core::api::EventLoopError> {
        self.quit_loop
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), i_slint_core::api::EventLoopError> {
        self.user_event_channel
            .send(event)
            .map_err(|_| i_slint_core::api::EventLoopError::EventLoopTerminated)
    }
}

pub struct Backend {
    sel_clipboard: RefCell<Option<String>>,
    output: Rc<RefCell<DumbBufferDisplay>>,
    clipboard: RefCell<Option<String>>,
    window: Rc<SlintWindow>,
    proxy: BackendProxy,
    input_handler: RefCell<EvdevInputHandler>,
    rx: RefCell<UnboundedReceiver<Box<dyn FnOnce() + Send>>>,

    video_input_socket: Option<tempfile::NamedTempFile<UnixDatagram>>,

    physical_size: PhysicalSize,
}

struct OutputFrameView<'a> {
    width: u32,
    height: u32,
    data: &'a [u8],
}

fn calculate_mapping_rect(
    source_width: u32,
    source_height: u32,
    target_width: u32,
    target_height: u32,
    config: VideoPreviewConfig,
) -> Option<(ImRect, ImRect)> {
    // Get the ratio when scaling source to fit the window
    let ratio =
        calculate_aspect_ratio_fit(source_width, source_height, target_width, target_height);

    // Interpolate scale_factor to get the final scaling ratio.
    let t = config.scale_factor as f64 / 255.0;
    let final_ratio = ratio * (1.0 - t) + 1.0 * t;

    // Calculate the source rectangle size before scaling
    // "virtual" rect means that the rect can be actually larger than source frame size
    let src_virtual_rect_width = (target_width as f64 / final_ratio) as u32;
    let src_virtual_rect_height = (target_height as f64 / final_ratio) as u32;
    // Calculate the source rectangle position.
    // first, convert the "screen pixel" offset to "source video pixel" offset.

    let video_center_x = (source_width as i32) / 2;
    let video_center_y = (source_height as i32) / 2;
    let offset_x_src = config.offset.0 as i32;
    let offset_y_src = config.offset.1 as i32;
    let src_virtual_rect_x = (video_center_x + offset_x_src) - (src_virtual_rect_width as i32) / 2;
    let src_virtual_rect_y = (video_center_y + offset_y_src) - (src_virtual_rect_height as i32) / 2;

    let src_virtual_rect_x2 = src_virtual_rect_x + (src_virtual_rect_width as i32);
    let src_virtual_rect_y2 = src_virtual_rect_y + (src_virtual_rect_height as i32);

    let src_rect_overflow_x = (-src_virtual_rect_x).max(0);
    let src_rect_overflow_y = (-src_virtual_rect_y).max(0);

    let src_rect_overflow_x2 = (src_virtual_rect_x2 - (source_width as i32)).max(0);
    let src_rect_overflow_y2 = (src_virtual_rect_y2 - (source_height as i32)).max(0);

    // align to 2, or else RGA will report IllegalParam
    let mask = 0xFFFFFFFEu32;

    let src_rect_x: u32 = (src_virtual_rect_x + src_rect_overflow_x).try_into().ok()?;
    let src_rect_y: u32 = (src_virtual_rect_y + src_rect_overflow_y).try_into().ok()?;

    let src_rect_x2: u32 = (src_virtual_rect_x2 - src_rect_overflow_x2)
        .try_into()
        .ok()?;
    let src_rect_y2: u32 = (src_virtual_rect_y2 - src_rect_overflow_y2)
        .try_into()
        .ok()?;

    if src_rect_x2 <= src_rect_x || src_rect_y2 <= src_rect_y {
        return None;
    }

    let mut src_rect = ImRect {
        x: src_rect_x & mask,
        y: src_rect_y & mask,
        width: (src_rect_x2 - src_rect_x) & mask,
        height: (src_rect_y2 - src_rect_y) & mask,
    };

    // Calculate the dest rectangle in the window
    // the border of the "virtual rect" corresponds to the border of the window
    // map the src_rect in the "virtual rect" to dest_rect in the window
    let dest_rect_x = (src_rect_overflow_x as f64 * final_ratio) as u32;
    let dest_rect_y = ((src_rect_overflow_y as f64 * final_ratio) as i32) as u32;
    let dest_rect_x2 =
        (target_width as i32 - (src_rect_overflow_x2 as f64 * final_ratio) as i32) as u32;
    let dest_rect_y2 =
        (target_height as i32 - (src_rect_overflow_y2 as f64 * final_ratio) as i32) as u32;
    let mut dst_rect = ImRect {
        x: dest_rect_x,
        y: dest_rect_y,
        width: (dest_rect_x2 - dest_rect_x),
        height: (dest_rect_y2 - dest_rect_y),
    };

    trace!(
        "Mapping rect: src_rect: {:?}, dst_rect: {:?}, final_ratio: {}, offset: {:?}",
        src_rect,
        dst_rect,
        final_ratio,
        config.offset
    );

    // When scaling is 100% (original size), when the calculated width or height is odd,
    // it will be masked to even on the src side, causing dst width/height to be 1 pixel bigger.
    // fix it here.
    if (final_ratio - 1.0).abs() < 0.0000001 {
        dst_rect.width = dst_rect.width.min(src_rect.width);
        dst_rect.height = dst_rect.height.min(src_rect.height);
    }

    if src_rect.width < 2 || src_rect.height < 2 || dst_rect.width < 2 || dst_rect.height < 2 {
        return None;
    }

    // due to hardware limitation, x and y cannot be 1, need to fixup
    rga_fixup(&mut src_rect.x);
    rga_fixup(&mut src_rect.y);
    rga_fixup(&mut dst_rect.x);
    rga_fixup(&mut dst_rect.y);
    Some((src_rect, dst_rect))
}

fn rga_fixup(num: &mut u32) {
    if *num == 1 {
        *num = 0;
    }
}

fn output_frame_view<'a>(
    rga: &OwnedRgaBuffer,
    data: &'a [u8],
) -> Result<OutputFrameView<'a>, PlatformError> {
    PixelFormat::try_from(rga.format()).map_err(|e| PlatformError::Other(e.to_string()))?;
    Ok(OutputFrameView {
        width: rga.width(),
        height: rga.height(),
        data,
    })
}

fn drain_video_socket_to_latest(
    socket: &UnixDatagram,
    frame: (VideoFrameInfo, OwnedFd),
) -> Result<((VideoFrameInfo, OwnedFd), usize), std::io::Error> {
    let mut latest_frame = frame;
    let mut dropped_frames = 0;

    while let Some(frame) = try_recv_video_frame(socket)? {
        latest_frame = frame;
        dropped_frames += 1;
    }

    Ok((latest_frame, dropped_frames))
}

/// Encode to a temporary name and rename into place: whoever asked polls
/// for `path` and must never see a partial file.
fn write_png(path: &std::path::Path, frame: &OutputFrameView<'_>) {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let mut file = match std::fs::File::create(&tmp) {
        Ok(f) => f,
        Err(e) => {
            error!("Failed to create screenshot file: {}", e);
            return;
        }
    };
    // Finish the PNG stream and flush explicitly: both would otherwise happen
    // on drop, where their errors are lost.
    let res = (|| -> Result<(), String> {
        let mut out = std::io::BufWriter::new(&mut file);
        let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer
            .write_image_data(frame.data)
            .map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
        std::io::Write::flush(&mut out).map_err(|e| e.to_string())
    })();
    drop(file);
    if let Err(e) = res.and_then(|()| std::fs::rename(&tmp, path).map_err(|e| e.to_string())) {
        error!("Failed to save screenshot: {}", e);
        let _ = std::fs::remove_file(&tmp);
    }
}

fn screenshot(rga: &OwnedRgaBuffer, path: &std::path::Path) {
    let access = rga.dma_buffer().read();
    let frame = match output_frame_view(rga, &access) {
        Ok(frame) => frame,
        Err(e) => {
            error!("Failed to read screenshot buffer: {}", e);
            return;
        }
    };
    write_png(path, &frame);
}

impl Backend {
    pub fn new() -> Result<Self, PlatformError> {
        let (tx, rx) = mpsc::unbounded_channel();

        let display_format = PixelFormat::ABGR8888;
        let output =
            DumbBufferDisplay::new(display_format.try_into().unwrap(), display_format.bpp())?;

        let mode = output.connector().modes()[0];
        let physical_size = PhysicalSize::new(mode.size().0 as u32, mode.size().1 as u32); // or else mb_size will overflow
        let window = SlintWindow::new(physical_size, display_format)?;

        let (special_event_tx, _) = tokio::sync::broadcast::channel(10);
        let (dpms_on_tx, dpms_on_rx) = tokio::sync::watch::channel(true); // Start with DPMS on

        let input_handler =
            EvdevInputHandler::new(window.clone(), special_event_tx.clone(), dpms_on_rx.clone())
                .map_err(|e| PlatformError::Other(e.to_string()))?;

        let video_input_socket = match tempfile::Builder::new()
            .prefix("leafkvm-gui-video-in")
            .make(|path| UnixDatagram::bind(path))
        {
            Ok(sock) => Some(sock),
            Err(e) => {
                warn!(
                    "Failed to create video input socket: {}, video preview will be disabled",
                    e
                );
                None
            }
        };

        let (display_settings, _) = tokio::sync::watch::channel(DisplaySettings::default());

        {
            // start brightness daemon
            let event_rx = special_event_tx.subscribe();
            let settings = display_settings.clone();
            tokio::spawn(async move {
                crate::brightness::brightness_daemon(event_rx, settings.subscribe(), dpms_on_tx)
                    .await
            });
        }

        let (request_screenshot, _) = tokio::sync::broadcast::channel(1);

        Ok(Backend {
            sel_clipboard: Default::default(),
            clipboard: Default::default(),
            output: Rc::new(RefCell::new(output)),
            window,
            proxy: BackendProxy {
                quit_loop: Arc::new(AtomicBool::new(false)),
                user_event_channel: tx,
                show_video: Arc::new(std::sync::Mutex::new(VideoPreviewConfig {
                    scale_factor: 0,
                    offset: (0, 0),
                    show: false,
                })),
                video_input_socket_path: video_input_socket
                    .as_ref()
                    .map(|s| s.path().to_path_buf()),
                special_event_tx,
                display_settings,
                request_screenshot: request_screenshot.clone(),
                dpms_on_rx,
            },
            input_handler: RefCell::new(input_handler),
            rx: RefCell::new(rx),
            video_input_socket,
            physical_size,
        })
    }

    pub fn window(&self) -> &SlintWindow {
        &self.window
    }

    pub fn get_proxy(&self) -> &BackendProxy {
        &self.proxy
    }

    pub async fn main_loop(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut disp_settings_rx = self.proxy.get_display_settings_sender().subscribe();
        let mut request_screenshot_rx = self.proxy.request_screenshot.subscribe();
        let mut dpms_on_rx = self.proxy.dpms_on_rx.clone();
        let mut dpms_on = false;
        'outer: loop {
            self.window.needs_redraw.replace(true);
            let mut last_video_frame: Option<(VideoFrameInfo, OwnedFd)> = None;
            let rotation = (*disp_settings_rx.borrow()).rotate;
            let mut screenshot_path: Option<std::path::PathBuf> = None;

            let (vwidth, vheight) =
                rotation.rotate_w_h(self.physical_size.width, self.physical_size.height);

            self.window
                .window
                .set_size(WindowSize::Physical(PhysicalSize {
                    width: vwidth,
                    height: vheight,
                }));

            let display_format =
                PixelFormat::try_from(self.output.borrow().back_buffer.borrow().format())?;

            let mut video_rga_cvt_buffer =
                OwnedRgaBuffer::new(vwidth, vheight, display_format.try_into().unwrap())?;
            let mut comp_rga_buffer =
                OwnedRgaBuffer::new(vwidth, vheight, display_format.try_into().unwrap())?;

            let mut video_preview = crate::video_preview::VideoPreview::default();

            let mut next_cbs: Vec<Box<dyn FnOnce() + Send>> = vec![];
            let mut last_render_video = VideoPreviewConfig::default();

            let mut pending_clear_video_frame = false;

            while !self
                .proxy
                .quit_loop
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                let cbs = std::mem::take(&mut next_cbs);
                for cb in cbs.into_iter() {
                    cb();
                }

                i_slint_core::platform::update_timers_and_animations();

                let render_video = *self.proxy.show_video.lock().unwrap();
                trace!("Render video: {}", render_video.show);

                if !render_video.show {
                    // Always clear last_frame if we are not rendering video, to close the FD
                    last_video_frame.take();
                }
                let redraw_video = last_video_frame.is_some();
                if last_render_video != render_video {
                    // If the rendering settings changed, we want to clear the canvas to avoid artifacts
                    pending_clear_video_frame = true;
                }

                // When we are shutting off video rendering, clear the canvas immediately
                // When rendering settings changed,
                // clear the canvas only when there is no new frame to avoid flickering.
                if pending_clear_video_frame && (!render_video.show || redraw_video) {
                    pending_clear_video_frame = false;
                    imfill_background(&mut video_rga_cvt_buffer, 0xFF000000u32)?;
                }

                last_render_video = render_video;

                if let Some((info, frame)) = std::mem::take(&mut last_video_frame) {
                    let now = std::time::SystemTime::now();
                    if let Ok(elapsed) = now.duration_since(info.sent_ts) {
                        if elapsed.as_millis() > 30 {
                            log::warn!(
                                "frame info arrives {} ms more than 30 ms: {:?}, now is {:?}",
                                elapsed.as_millis(),
                                &info,
                                now
                            );
                        }
                    }
                    trace!("We need to redraw video");

                    if let Some((src_rect, dest_rect)) = calculate_mapping_rect(
                        info.width,
                        info.height,
                        vwidth,
                        vheight,
                        render_video,
                    ) {
                        if let Err(e) = video_preview.render(
                            info,
                            frame.as_fd(),
                            src_rect,
                            &mut video_rga_cvt_buffer,
                            dest_rect,
                            display_format,
                        ) {
                            error!("Failed to render preview: {e}");
                        }
                    }
                }

                let redraw_window =
                    self.window.needs_redraw.replace(false) || last_render_video != render_video;
                if redraw_window {
                    trace!("We need to redraw window");

                    let start_time = Instant::now();
                    self.window.render()?;
                    let end_time = Instant::now();
                    let render_duration = end_time - start_time;
                    debug!("Render time: {:?}", render_duration);
                }

                // Check if DPMS state should change (decision made by brightness thread)
                let dpms_should_be_on = *dpms_on_rx.borrow();
                if dpms_should_be_on != dpms_on {
                    if dpms_should_be_on {
                        info!("Turning DPMS ON");
                        if let Err(e) = self.output.borrow().drm_output.set_dpms(true) {
                            warn!("Failed to set DPMS ON: {}", e);
                        }
                        dpms_on = true;
                        // Force a full redraw after turning DPMS back on
                        self.window.needs_redraw.replace(true);
                    } else {
                        info!("Turning DPMS OFF");
                        if let Err(e) = self.output.borrow().drm_output.set_dpms(false) {
                            warn!("Failed to set DPMS OFF: {}", e);
                        }
                        dpms_on = false;
                    }
                }

                if redraw_window || redraw_video || screenshot_path.is_some() {
                    let mut output = self.output.borrow_mut();
                    let window_buffer = self.window.buf.lock().unwrap();

                    // The window over the video by the window's own alpha:
                    // Slint leaves the video area fully transparent, so rounded
                    // overlay corners blend with the video instead of leaving
                    // key-colored residue. Slint writes premultiplied pixels and
                    // the RGA adds the source color as is when
                    // `IM_ALPHA_BLEND_PRE_MUL` is off (measured: that flag makes
                    // the RGA multiply by alpha itself), so the flag stays off.
                    let final_buffer: &OwnedRgaBuffer = if render_video.show {
                        imcomposite(
                            &window_buffer,
                            &video_rga_cvt_buffer,
                            &mut comp_rga_buffer,
                            AlphaBlendMode::SrcOver,
                            false,
                        )?;
                        &comp_rga_buffer
                    } else {
                        &*window_buffer
                    };

                    if let Some(path) = screenshot_path.take() {
                        screenshot(final_buffer, &path);
                        // Debugging aid: also dump the layers that went into
                        // the frame next to it (raw Slint output, after the
                        // color key, and the converted video).
                        if std::env::var_os("LEAFKVM_GUI_DUMP_LAYERS").is_some() {
                            screenshot(&window_buffer, &path.with_extension("ui.png"));
                            screenshot(&video_rga_cvt_buffer, &path.with_extension("video.png"));
                        }
                    }

                    {
                        let out_buffer = output.back_buffer.borrow();
                        let wstride = out_buffer.pitch() / display_format.channels();

                        let mut out_rga = BorrowedRgaBuffer::new_stride(
                            out_buffer.as_fd(),
                            out_buffer.len(),
                            out_buffer.size().0,
                            out_buffer.size().1,
                            display_format.try_into().unwrap(),
                            wstride,
                            out_buffer.size().1,
                        )?;

                        imrotate(final_buffer, &mut out_rga, rotation.into())?;
                    }

                    // Skip present() when DPMS is OFF, as page flip won't work
                    if dpms_on {
                        trace!("We did redrawn and going to present");
                        output.present()?;
                        trace!("Redraw done!");
                    } else {
                        trace!("DPMS is OFF, skipping present");
                    }
                }

                let timeout = if self.window.window.has_active_animations() {
                    trace!("We have active animations, request redraw and sleep 33 ms!");
                    self.window.window.request_redraw();
                    Duration::from_micros(16_666)
                } else if let Some(next_timeout) =
                    i_slint_core::platform::duration_until_next_timer_update()
                {
                    trace!("Slint asks us to sleep {:?}", &next_timeout);
                    next_timeout
                } else {
                    trace!("We would like to sleep 500 ms");
                    Duration::from_millis(500)
                };

                let mut slp = Box::pin(tokio::time::sleep(timeout));
                loop {
                    let mut input = self.input_handler.borrow_mut();

                    let recv_cbs = async move {
                        let mut cbs = vec![];
                        while let Ok(cb) = self.rx.borrow_mut().try_recv() {
                            cbs.push(cb);
                        }

                        if cbs.is_empty() {
                            if let Some(msg) = self.rx.borrow_mut().recv().await {
                                cbs.push(msg);
                            } else {
                                warn!("Message channel closed?");
                            }
                        }

                        cbs
                    };

                    tokio::select! {
                        _ = &mut slp => {
                            trace!("Sleep returns");
                            break;
                        },
                        recved_cbs = recv_cbs => {
                            trace!("Receiving cbs");
                            next_cbs = recved_cbs;
                            break;
                        },
                        result = input.process_events(rotation) => {
                            result?;
                            // Input may update Slint state; render it promptly.
                            break;
                        }
                        // Even if render_video is false, we still need to receive video frames
                        // to avoid leaking video buffer FD (some FD might stuck in the socket buffer if not read out).
                        frame_recv_res = async {
                            match self.video_input_socket.as_ref() {
                                Some(sock) => recv_video_frame(sock.as_file()).await,
                                None => std::future::pending().await,
                            }
                        } => {
                            match frame_recv_res {
                                Ok(frame) => {
                                    let (latest_frame, dropped_frames) = match self.video_input_socket.as_ref() {
                                        Some(sock) => drain_video_socket_to_latest(sock.as_file(), frame),
                                        None => Ok((frame, 0)),
                                    }?;
                                    let (info, frame) = latest_frame;
                                    if dropped_frames > 0 {
                                        warn!("Dropped {} stale preview frames before redraw", dropped_frames);
                                    }
                                    trace!("Received video frame info: {:?}", info);
                                    last_video_frame = Some((info, frame));
                                    break;
                                }
                                Err(e) => {
                                    error!("Failed to receive video frame: {}", e);
                                    last_video_frame = None;
                                    // set show_video to false to stop rendering video
                                    self.proxy.show_video.lock().unwrap().show = false;
                                }
                            }
                        }
                        _ = disp_settings_rx.wait_for(|r| r.rotate != rotation) => {
                            trace!("Display settings changed");
                            continue 'outer;
                        }
                        path = request_screenshot_rx.recv() => {
                            trace!("Request screenshot received");
                            if let Ok(path) = path {
                                screenshot_path = Some(path);
                            }
                        }
                        _ = dpms_on_rx.changed() => {
                            trace!("DPMS state should change to: {}", *dpms_on_rx.borrow());
                            break;
                        }
                    }
                }
            }

            info!("Quiting the loop!");
        }
    }
}

impl i_slint_core::platform::Platform for Backend {
    fn create_window_adapter(
        &self,
    ) -> Result<std::rc::Rc<dyn i_slint_core::window::WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn i_slint_core::platform::EventLoopProxy>> {
        Some(Box::new(self.proxy.clone()))
    }

    fn process_events(
        &self,
        timeout: Option<core::time::Duration>,
        _: InternalToken,
    ) -> Result<core::ops::ControlFlow<()>, PlatformError> {
        trace!("process_events(timeout = {:?})", timeout);
        Ok(core::ops::ControlFlow::Continue(()))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        Handle::current()
            .block_on(self.main_loop())
            .map_err(PlatformError::OtherError)
    }

    fn clipboard_text(&self, clipboard: i_slint_core::platform::Clipboard) -> Option<String> {
        match clipboard {
            i_slint_core::platform::Clipboard::DefaultClipboard => self.clipboard.borrow().clone(),
            i_slint_core::platform::Clipboard::SelectionClipboard => {
                self.sel_clipboard.borrow().clone()
            }
            _ => None,
        }
    }
    fn set_clipboard_text(&self, text: &str, clipboard: i_slint_core::platform::Clipboard) {
        match clipboard {
            i_slint_core::platform::Clipboard::DefaultClipboard => {
                *self.clipboard.borrow_mut() = Some(text.into())
            }
            i_slint_core::platform::Clipboard::SelectionClipboard => {
                *self.sel_clipboard.borrow_mut() = Some(text.into())
            }
            _ => (),
        }
    }
}
