// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Direct evdev input for the appliance's built-in touch panel and RST button.
//! libevdev handles the kernel protocol and SYN_DROPPED recovery. Device
//! discovery reads devtmpfs/sysfs, so input does not wait for udev coldplug.

use std::future::poll_fn;
use std::io;
use std::rc::Rc;
use std::task::{ready, Context, Poll};
use std::time::Duration;

use i_slint_core::api::LogicalPosition;
use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::logical_point_from_api;
use i_slint_core::window::{WindowAdapter, WindowInner};
use leafkvm_common::{Rotation, SpecialEvent};
use log::{debug, info, trace, warn};
use tokio::time::{Instant, Interval, MissedTickBehavior};

use crate::window::SlintWindow;
use leafkvm_evdev::codes::*;
use leafkvm_evdev::{devices_named, AsyncDevice, Device, DeviceInfo, ReadEvent};

const INPUT_NAMES: &[&str] = &["CST128 TouchScreen", "adc-keys"];
const MAX_FRAMES_PER_BATCH: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Contact {
    tracking_id: i32,
    /// Coordinates normalized to [0, 1], before display rotation/scaling.
    position: (f32, f32),
}

#[derive(Debug, Default)]
struct Frame {
    cancelled: bool,
    contacts: Vec<Option<Contact>>,
    reset: bool,
}

#[derive(Clone, Copy)]
struct Axis {
    min: i32,
    max: i32,
}
impl Axis {
    fn normalize(self, value: i32) -> f32 {
        ((value as f64 - self.min as f64) / (self.max as f64 - self.min as f64)).clamp(0., 1.)
            as f32
    }
}

struct InputReader {
    input: AsyncDevice,
    axes: Option<(Axis, Axis)>,
    mt: bool,
    slots: usize,
    initial: bool,
}

impl InputReader {
    fn new(device: Device) -> io::Result<Self> {
        let axes = |x, y| {
            let axis = |code| {
                device
                    .abs_info(code)
                    .filter(|a| a.maximum > a.minimum)
                    .map(|a| Axis {
                        min: a.minimum,
                        max: a.maximum,
                    })
            };
            Some((axis(x)?, axis(y)?))
        };
        let mt_axes = axes(ABS_MT_POSITION_X, ABS_MT_POSITION_Y);
        let mt = mt_axes.is_some()
            && device.slot_count() > 0
            && device.has_event(EV_ABS, ABS_MT_TRACKING_ID);
        let axes = if mt {
            mt_axes
        } else if device.has_event(EV_KEY, BTN_TOUCH) {
            axes(ABS_X, ABS_Y)
        } else {
            None
        };
        if axes.is_none() && !device.has_event(EV_KEY, KEY_VOLUMEUP) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "input has no touch/reset capability",
            ));
        }
        let slots = if mt {
            device.slot_count()
        } else {
            usize::from(axes.is_some())
        };
        if slots > 256 {
            return Err(io::Error::other("too many evdev touch slots"));
        }
        Ok(Self {
            input: AsyncDevice::new(device)?,
            axes,
            mt,
            slots,
            initial: true,
        })
    }

    fn slots(&self) -> usize {
        self.slots
    }

    fn snapshot(&self) -> Frame {
        let device = self.input.device();
        let mut frame = Frame {
            reset: device.event_value(EV_KEY, KEY_VOLUMEUP) != 0,
            ..Frame::default()
        };
        if let Some((x, y)) = self.axes {
            for slot in 0..self.slots {
                let value = |code| device.slot_value(slot, code).unwrap_or(0);
                let tracking_id = if self.mt {
                    value(ABS_MT_TRACKING_ID)
                } else if device.event_value(EV_KEY, BTN_TOUCH) != 0 {
                    0
                } else {
                    -1
                };
                frame.contacts.push((tracking_id >= 0).then(|| Contact {
                    tracking_id,
                    position: if self.mt {
                        (
                            x.normalize(value(ABS_MT_POSITION_X)),
                            y.normalize(value(ABS_MT_POSITION_Y)),
                        )
                    } else {
                        (
                            x.normalize(device.event_value(EV_ABS, ABS_X)),
                            y.normalize(device.event_value(EV_ABS, ABS_Y)),
                        )
                    },
                }));
            }
        }
        frame
    }

    /// Retain partial reports/recovery across select! cancellation. GUI policy
    /// cancels contacts on SyncStarted and samples repaired state at SyncFinished.
    fn poll_frame(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<Frame>> {
        if self.initial {
            self.initial = false;
            return Poll::Ready(Ok(self.snapshot()));
        }
        loop {
            match ready!(self.input.poll_next_event(cx))? {
                ReadEvent::SyncStarted => {
                    return Poll::Ready(Ok(Frame {
                        cancelled: true,
                        ..Frame::default()
                    }))
                }
                ReadEvent::SyncFinished => return Poll::Ready(Ok(self.snapshot())),
                ReadEvent::Event(event) if event.kind == EV_SYN && event.code == SYN_REPORT => {
                    return Poll::Ready(Ok(self.snapshot()))
                }
                _ => {}
            }
        }
    }
}

#[derive(Default)]
struct TouchSlots(Vec<Option<Contact>>);

impl TouchSlots {
    fn update(&mut self, contacts: Vec<Option<Contact>>) -> Vec<(usize, Contact, TouchPhase)> {
        self.0.resize(contacts.len(), None);
        let mut changes = Vec::new();
        for (slot, (old, new)) in self.0.iter().zip(&contacts).enumerate() {
            if old.map(|c| c.tracking_id) != new.map(|c| c.tracking_id) {
                if let Some(c) = old {
                    changes.push((slot, *c, TouchPhase::Ended));
                }
                if let Some(c) = new {
                    changes.push((slot, *c, TouchPhase::Started));
                }
            } else if old != new {
                if let Some(c) = new {
                    changes.push((slot, *c, TouchPhase::Moved));
                }
            }
        }
        self.0 = contacts;
        changes
    }

    fn cancel(&mut self) -> Vec<(usize, Contact, TouchPhase)> {
        self.0
            .iter_mut()
            .enumerate()
            .filter_map(|(slot, c)| c.take().map(|c| (slot, c, TouchPhase::Cancelled)))
            .collect()
    }
}

struct InputDevice {
    info: DeviceInfo,
    reader: InputReader,
    slot_base: i32,
    touches: TouchSlots,
    suppress_touch: bool,
    reset: bool,
}

pub struct EvdevInputHandler {
    window: Rc<SlintWindow>,
    special_event_tx: tokio::sync::broadcast::Sender<SpecialEvent>,
    screen_awake: tokio::sync::watch::Receiver<bool>,
    devices: Vec<InputDevice>,
    next_slot_base: i32,
    next_device: usize,
    refresh: Interval,
}

impl EvdevInputHandler {
    pub fn new(
        window: Rc<SlintWindow>,
        special_event_tx: tokio::sync::broadcast::Sender<SpecialEvent>,
        screen_awake: tokio::sync::watch::Receiver<bool>,
    ) -> io::Result<Self> {
        let mut refresh = tokio::time::interval_at(
            Instant::now() + Duration::from_millis(500),
            Duration::from_millis(500),
        );
        refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut handler = Self {
            window,
            special_event_tx,
            screen_awake,
            devices: Vec::new(),
            next_slot_base: 0,
            next_device: 0,
            refresh,
        };
        handler.rescan(Rotation::R0)?;
        Ok(handler)
    }

    /// Sysfs names select the built-in devices before any evdev open. Comparing
    /// identities also handles unplug/replug with a reused event number.
    fn rescan(&mut self, rotation: Rotation) -> io::Result<()> {
        let present = devices_named(INPUT_NAMES)?;
        for index in (0..self.devices.len()).rev() {
            if !present.contains(&self.devices[index].info) {
                self.remove_device(index, rotation)?;
            }
        }
        for info in present {
            if self.devices.iter().any(|d| d.info == info) {
                continue;
            }
            match info.open().and_then(InputReader::new) {
                Ok(reader) => {
                    let slot_base = self.next_slot_base;
                    self.next_slot_base = slot_base
                        .checked_add(reader.slots() as i32)
                        .ok_or_else(|| io::Error::other("evdev touch ID space exhausted"))?;
                    info!("Input {}: {}", info.path.display(), info.name);
                    self.devices.push(InputDevice {
                        info,
                        reader,
                        slot_base,
                        touches: TouchSlots::default(),
                        suppress_touch: false,
                        reset: false,
                    });
                }
                Err(e) => debug!("Input {} not ready: {e}", info.path.display()),
            }
        }
        Ok(())
    }

    fn position(&self, pos: (f32, f32), rotation: Rotation) -> LogicalPosition {
        let size = self
            .window
            .window()
            .size()
            .to_logical(self.window.window().scale_factor());
        map_position(pos, rotation, size.width, size.height)
    }

    fn dispatch_touches(
        &self,
        base: i32,
        touches: Vec<(usize, Contact, TouchPhase)>,
        rotation: Rotation,
        suppress: bool,
    ) {
        for (slot, contact, phase) in touches {
            if matches!(phase, TouchPhase::Started) {
                let _ = self.special_event_tx.send(SpecialEvent::ScreenTouch);
            }
            if suppress {
                continue;
            }
            let pos = self.position(contact.position, rotation);
            trace!("Touch {}: {phase:?} at {pos:?}", base + slot as i32);
            WindowInner::from_pub(self.window.window()).process_touch_input(
                base + slot as i32,
                logical_point_from_api(pos),
                phase,
            );
        }
    }

    fn apply_frame(&mut self, index: usize, frame: Frame, rotation: Rotation) -> io::Result<()> {
        let device = &mut self.devices[index];
        // suppress the first touch that wakes the screen
        if device.touches.0.iter().all(Option::is_none)
            && frame.contacts.iter().any(Option::is_some)
            && !*self.screen_awake.borrow()
        {
            device.suppress_touch = true;
        }
        let changes = if frame.cancelled {
            device.touches.cancel()
        } else {
            device.touches.update(frame.contacts)
        };
        let base = device.slot_base;
        let suppress = device.suppress_touch;
        self.dispatch_touches(base, changes, rotation, suppress);
        let device = &mut self.devices[index];
        if !frame.cancelled && device.touches.0.iter().all(Option::is_none) {
            device.suppress_touch = false;
        }
        if device.reset != frame.reset {
            device.reset = frame.reset;
            trace!("RST pressed={}", frame.reset);
            let _ = self.special_event_tx.send(if frame.reset {
                SpecialEvent::PhysicalButtonPressed(0)
            } else {
                SpecialEvent::PhysicalButtonReleased(0)
            });
        }
        Ok(())
    }

    fn remove_device(&mut self, index: usize, rotation: Rotation) -> io::Result<()> {
        self.apply_frame(
            index,
            Frame {
                cancelled: true,
                ..Frame::default()
            },
            rotation,
        )?;
        let device = self.devices.remove(index);
        info!("Input removed: {}", device.info.path.display());
        Ok(())
    }

    fn poll_devices(
        devices: &mut [InputDevice],
        next: &mut usize,
        cx: &mut Context<'_>,
    ) -> Poll<(usize, io::Result<Frame>)> {
        for offset in 0..devices.len() {
            let index = (*next + offset) % devices.len();
            if let Poll::Ready(result) = devices[index].reader.poll_frame(cx) {
                *next = index + 1;
                return Poll::Ready((index, result));
            }
        }
        Poll::Pending
    }

    fn handle_frame(
        &mut self,
        index: usize,
        result: io::Result<Frame>,
        rotation: Rotation,
    ) -> io::Result<()> {
        match result {
            Ok(frame) => self.apply_frame(index, frame, rotation),
            Err(e) => {
                warn!("Input {}: {e}", self.devices[index].info.path.display());
                self.remove_device(index, rotation)
            }
        }
    }

    /// Cancellation-safe: libevdev retains partial reports and buffered events
    /// across calls; successful frames are dispatched before this future yields.
    pub async fn process_events(&mut self, rotation: Rotation) -> io::Result<()> {
        let devices = &mut self.devices;
        let next = &mut self.next_device;
        let events = poll_fn(|cx| Self::poll_devices(devices, next, cx));
        tokio::select! {
            (index, result) = events => self.handle_frame(index, result, rotation),
            _ = self.refresh.tick() => self.rescan(rotation),
        }?;

        // Like libinput_dispatch(), drain queued reports before drawing. Drawing
        // after each SYN_REPORT makes input lag accumulate whenever touch samples
        // arrive faster than page flips. Keep every transition in order, including
        // release/repress and recovery; only the intermediate renders are skipped.
        poll_fn(|cx| {
            // Bound work under a continuously flooding device so callbacks,
            // timers and rendering still get a turn. Devices are polled in turn.
            for _ in 1..MAX_FRAMES_PER_BATCH {
                let Poll::Ready((index, result)) =
                    Self::poll_devices(&mut self.devices, &mut self.next_device, cx)
                else {
                    break;
                };
                self.handle_frame(index, result, rotation)?;
            }
            Poll::Ready(Ok(()))
        })
        .await
    }
}

fn map_position(pos: (f32, f32), rotation: Rotation, width: f32, height: f32) -> LogicalPosition {
    let rotation = inverse_rotation(rotation);
    let (width, height) = rotation.rotate_w_h(width, height);
    let (x, y) = rotation.rotate_x_y(pos.0 * width, pos.1 * height, width, height);
    LogicalPosition::new(x, y)
}

fn inverse_rotation(rotation: Rotation) -> Rotation {
    match rotation {
        Rotation::R90 => Rotation::R270,
        Rotation::R270 => Rotation::R90,
        r => r,
    }
}
