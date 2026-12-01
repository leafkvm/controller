// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use clap::{Parser, Subcommand};
use leafkvm_common::{display::DisplaySettings, SpecialEvent, VideoPreviewConfig};
use std::path::PathBuf;
use std::sync::OnceLock;

mod api;
mod main_ui;
mod runtime_status;
mod systemd;
mod touch_test_ui;
mod utils;
mod virtual_media;

#[derive(Subcommand)]
pub enum RunMode {
    TouchTest,
}

#[derive(Parser)]
pub struct Cli {
    /// Override the leafkvm-server control socket.
    #[clap(long)]
    pub control_socket: Option<PathBuf>,
    #[clap(subcommand)]
    pub mode: Option<RunMode>,
}

pub struct BackendProxyContainer {
    #[cfg(feature = "slint-drm")]
    backend_proxy: slint_drm::backend::BackendProxy,
    #[cfg(not(feature = "slint-drm"))]
    fake_special_event_tx: tokio::sync::broadcast::Sender<SpecialEvent>,
}

#[cfg(feature = "slint-drm")]
impl BackendProxyContainer {
    pub fn set_show_video(&self, show: VideoPreviewConfig) {
        self.backend_proxy.set_show_video(show);
    }

    pub fn get_video_socket_path(&self) -> Option<PathBuf> {
        self.backend_proxy.get_video_input_socket_path().cloned()
    }

    pub fn set_display_settings(&self, settings: DisplaySettings) {
        self.backend_proxy
            .get_display_settings_sender()
            .send(settings)
            .ok();
    }

    pub fn subscribe_special_event(&self) -> tokio::sync::broadcast::Receiver<SpecialEvent> {
        self.backend_proxy.subscribe_special_event()
    }

    pub fn request_screenshot(&self, path: std::path::PathBuf) {
        self.backend_proxy.request_screenshot(path);
    }

    pub fn reset_screen_timeout(&self) {
        self.backend_proxy.reset_screen_timeout();
    }
}

#[cfg(not(feature = "slint-drm"))]
impl BackendProxyContainer {
    pub fn set_show_video(&self, _show: VideoPreviewConfig) {}
    pub fn get_video_socket_path(&self) -> Option<PathBuf> {
        None
    }
    pub fn set_display_settings(&self, _settings: DisplaySettings) {}
    pub fn subscribe_special_event(&self) -> tokio::sync::broadcast::Receiver<SpecialEvent> {
        self.fake_special_event_tx.subscribe()
    }
    pub fn request_screenshot(&self, _path: std::path::PathBuf) {}
    pub fn reset_screen_timeout(&self) {}
}

static BACKEND_PROXY: OnceLock<BackendProxyContainer> = OnceLock::new();

fn main() {
    env_logger::builder()
        .parse_default_env()
        .format_timestamp_millis()
        .init();

    let tokio = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .max_blocking_threads(4)
        .build()
        .unwrap();

    let args = Cli::parse();

    tokio.block_on(async move {
        tokio::task::block_in_place(move || {
            #[cfg(feature = "slint-drm")]
            {
                use slint_drm::backend::Backend;

                let backend: Box<Backend> = Box::new(Backend::new().expect("backend"));

                BACKEND_PROXY
                    .set(BackendProxyContainer {
                        backend_proxy: backend.get_proxy().clone(),
                    })
                    .ok()
                    .unwrap();

                slint::platform::set_platform(backend).unwrap();

                // Slint's embedded MCP server for GUI debugging.
                // Runtime-gated on SLINT_MCP_PORT — without it, init() is
                // a no-op. Must run after set_platform() and before the
                // first window is shown (the server starts from a
                // window-shown hook). On winit builds the backend
                // selector performs this init itself via `slint/mcp`.
                #[cfg(feature = "mcp")]
                if let Err(e) = i_slint_backend_testing::mcp_server::init() {
                    log::warn!("Slint MCP server init failed: {e:?}");
                }
            }

            #[cfg(not(feature = "slint-drm"))]
            {
                BACKEND_PROXY
                    .set(BackendProxyContainer {
                        fake_special_event_tx: tokio::sync::broadcast::channel(10).0,
                    })
                    .ok()
                    .unwrap();
            }

            match args.mode {
                None => {
                    main_ui::run_app(args.control_socket).unwrap();
                }
                Some(RunMode::TouchTest) => {
                    touch_test_ui::run_touch_test().unwrap();
                }
            }
        });
    });
}
