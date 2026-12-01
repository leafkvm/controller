// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: GPL-3.0-only

use log::{info, warn};
use tokio::time::Instant;

use leafkvm_common::{display::DisplaySettings, SpecialEvent};

fn set_brightness(brightness: u8) {
    info!("Setting brightness to {}", brightness);
    let brightness_fp = "/sys/class/backlight/backlight/brightness";
    std::fs::write(brightness_fp, brightness.to_string()).unwrap_or_else(|e| {
        warn!("Failed to write brightness to {}: {}", brightness_fp, e);
    });
}

pub async fn brightness_daemon(
    mut event_rx: tokio::sync::broadcast::Receiver<SpecialEvent>,
    mut settings: tokio::sync::watch::Receiver<DisplaySettings>,
    dpms_on_tx: tokio::sync::watch::Sender<bool>,
) {
    let mut current_brightness = 255u8;
    let mut target_brightness = current_brightness;
    set_brightness(current_brightness);

    let mut last_action_time = Instant::now();
    loop {
        let cur_settings = *settings.borrow();

        /* Logic:
         * 1. if current_brightness is not equal to target_brightness, do an animation (interval 25ms; plus 30 / minus 5 each step)
         * 2. when received ScreenTouch or PhysicalButtonPressed from event_rx, or when settings changed, set target_brightness to max_brightness
         * (each time target_brightness is updated to max, update last_action_time)
         * 3. if no action for cur_settings.dim_after seconds, set target_brightness to 60% of max_brightness
         * 4. if no action for cur_settings.off_after seconds, set target_brightness to 0
         * 5. use tokio::select! to achieve above
         */

        let now = Instant::now();
        let elapsed = now.duration_since(last_action_time).as_secs();

        // Calculate what target brightness should be based on time elapsed
        if elapsed >= cur_settings.off_after as u64 && cur_settings.off_after > 0 {
            target_brightness = 0;
        } else if elapsed >= cur_settings.dim_after as u64 && cur_settings.dim_after > 0 {
            target_brightness = (cur_settings.max_brightness as f32 * 0.3) as u8;
        }

        tokio::select! {
            // Handle events
            event = event_rx.recv() => {
                match event {
                    Ok(SpecialEvent::ForceScreenOn) if !settings.borrow().wake_on_activity => {}
                    Ok(SpecialEvent::ScreenTouch) | Ok(SpecialEvent::PhysicalButtonPressed(_)) | Ok(SpecialEvent::ForceScreenOn) => {
                        target_brightness = cur_settings.max_brightness as u8;
                        last_action_time = Instant::now();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break, // Channel closed, exit the loop
                    _ => {}
                }
            }

            // Handle settings changes
            res = settings.changed() => {
                if res.is_err() {
                    // Channel closed, exit the loop
                    break;
                }
                let new_settings = *settings.borrow();
                if new_settings.wake_on_activity {
                    target_brightness = new_settings.max_brightness as u8;
                    last_action_time = Instant::now();
                }
            }

            // Animation timer - only active when brightness needs to change
            _ = tokio::time::sleep(tokio::time::Duration::from_millis(25)), if current_brightness != target_brightness => {
                if current_brightness < target_brightness {
                    // Increase brightness by 30, but don't exceed target
                    current_brightness = std::cmp::min(
                        current_brightness.saturating_add(30),
                        target_brightness
                    );
                } else {
                    // Decrease brightness by 5, but don't go below target
                    current_brightness = std::cmp::max(
                        current_brightness.saturating_sub(5),
                        target_brightness
                    );
                }
                set_brightness(current_brightness);
                // Send DPMS on/off decision based on brightness threshold
                let dpms_should_be_on = current_brightness >= 1;
                let _ = dpms_on_tx.send(dpms_should_be_on);
            }

            // Timeout to trigger dim or off actions
            _ = tokio::time::sleep(tokio::time::Duration::from_secs(1)) => {
                // Continue the loop to recalculate target brightness based on elapsed time
            }
        }
    }
}
