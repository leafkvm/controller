// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

//! LeafKVM's three HID interfaces. Report bytes are defined by `super::HidReports`.

#[derive(Clone, Copy)]
pub(super) enum HidKind {
    Keyboard,
    AbsoluteMouse,
    RelativeMouse,
}

impl HidKind {
    pub const ALL: [Self; 3] = [Self::Keyboard, Self::AbsoluteMouse, Self::RelativeMouse];

    pub fn name(self) -> &'static str {
        match self {
            Self::Keyboard => "hid.keyboard",
            Self::AbsoluteMouse => "hid.absolute_mouse",
            Self::RelativeMouse => "hid.relative_mouse",
        }
    }

    pub fn enabled(self, cfg: &leafkvm_common::proto::UsbConfig) -> bool {
        match self {
            Self::Keyboard => cfg.keyboard,
            Self::AbsoluteMouse => cfg.absolute_mouse,
            Self::RelativeMouse => cfg.relative_mouse,
        }
    }

    pub fn descriptor(self) -> HidDescriptor {
        match self {
            Self::Keyboard => keyboard(),
            Self::AbsoluteMouse => absolute_mouse(),
            Self::RelativeMouse => relative_mouse(),
        }
    }
}

pub(super) struct HidDescriptor {
    pub protocol: u8,
    pub sub_class: u8,
    pub report_desc: &'static [u8],
    pub report_len: u8,
    pub no_out_endpoint: bool,
}

fn keyboard() -> HidDescriptor {
    const KEYBOARD_DESC: &[u8] = &[
        0x05, 0x01, /* USAGE_PAGE (Generic Desktop)	          */
        0x09, 0x06, /* USAGE (Keyboard)                       */
        0xa1, 0x01, /* COLLECTION (Application)               */
        0x05, 0x07, /*   USAGE_PAGE (Keyboard)                */
        0x19, 0xe0, /*   USAGE_MINIMUM (Keyboard LeftControl) */
        0x29, 0xe7, /*   USAGE_MAXIMUM (Keyboard Right GUI)   */
        0x15, 0x00, /*   LOGICAL_MINIMUM (0)                  */
        0x25, 0x01, /*   LOGICAL_MAXIMUM (1)                  */
        0x75, 0x01, /*   REPORT_SIZE (1)                      */
        0x95, 0x08, /*   REPORT_COUNT (8)                     */
        0x81, 0x02, /*   INPUT (Data,Var,Abs)                 */
        0x95, 0x01, /*   REPORT_COUNT (1)                     */
        0x75, 0x08, /*   REPORT_SIZE (8)                      */
        0x81, 0x03, /*   INPUT (Cnst,Var,Abs)                 */
        0x95, 0x05, /*   REPORT_COUNT (5)                     */
        0x75, 0x01, /*   REPORT_SIZE (1)                      */
        0x05, 0x08, /*   USAGE_PAGE (LEDs)                    */
        0x19, 0x01, /*   USAGE_MINIMUM (Num Lock)             */
        0x29, 0x05, /*   USAGE_MAXIMUM (Kana)                 */
        0x91, 0x02, /*   OUTPUT (Data,Var,Abs)                */
        0x95, 0x01, /*   REPORT_COUNT (1)                     */
        0x75, 0x03, /*   REPORT_SIZE (3)                      */
        0x91, 0x03, /*   OUTPUT (Cnst,Var,Abs)                */
        0x95, 0x06, /*   REPORT_COUNT (6)                     */
        0x75, 0x08, /*   REPORT_SIZE (8)                      */
        0x15, 0x00, /*   LOGICAL_MINIMUM (0)                  */
        0x25, 0x65, /*   LOGICAL_MAXIMUM (101)                */
        0x05, 0x07, /*   USAGE_PAGE (Keyboard)                */
        0x19, 0x00, /*   USAGE_MINIMUM (Reserved)             */
        0x29, 0x65, /*   USAGE_MAXIMUM (Keyboard Application) */
        0x81, 0x00, /*   INPUT (Data,Ary,Abs)                 */
        0xc0, /* END_COLLECTION                         */
    ];

    HidDescriptor {
        protocol: 1,
        sub_class: 1,
        report_desc: KEYBOARD_DESC,
        report_len: 8,
        no_out_endpoint: false,
    }
}

fn absolute_mouse() -> HidDescriptor {
    #[rustfmt::skip]
    const ABS_MOUSE_DESC: &[u8] = &[
        0x05, 0x01, // Usage Page (Generic Desktop Ctrls)
        0x09, 0x02, // Usage (Mouse)
        0xA1, 0x01, // Collection (Application)
        // Report ID 1: Absolute Mouse Movement
        0x85, 0x01, //     Report ID (1)
        0x09, 0x01, //     Usage (Pointer)
        0xA1, 0x00, //     Collection (Physical)
        0x05, 0x09, //         Usage Page (Button)
        0x19, 0x01, //         Usage Minimum (0x01)
        0x29, 0x03, //         Usage Maximum (0x03)
        0x15, 0x00, //         Logical Minimum (0)
        0x25, 0x01, //         Logical Maximum (1)
        0x75, 0x01, //         Report Size (1)
        0x95, 0x03, //         Report Count (3)
        0x81, 0x02, //         Input (Data, Var, Abs)
        0x95, 0x01, //         Report Count (1)
        0x75, 0x05, //         Report Size (5)
        0x81, 0x03, //         Input (Cnst, Var, Abs)
        0x05, 0x01, //         Usage Page (Generic Desktop Ctrls)
        0x09, 0x30, //         Usage (X)
        0x09, 0x31, //         Usage (Y)
        0x16, 0x00, 0x00, //         Logical Minimum (0)
        0x26, 0xFF, 0x7F, //         Logical Maximum (32767)
        0x36, 0x00, 0x00, //         Physical Minimum (0)
        0x46, 0xFF, 0x7F, //         Physical Maximum (32767)
        0x75, 0x10, //         Report Size (16)
        0x95, 0x02, //         Report Count (2)
        0x81, 0x02, //         Input (Data, Var, Abs)
        0xC0, //     End Collection
        // Wheel and AC Pan share one Resolution Multiplier.
        0xA1, 0x02, // Logical collection
        0x85, super::scroll::FEATURE_ID,
        0x09, 0x48, // Resolution Multiplier
        0x15, 0x00, 0x25, 0x01, // Logical 0..1
        0x35, 0x01, 0x45, super::scroll::COUNTS_PER_NOTCH, // Physical 1..12
        0x75, 0x02, 0x95, 0x01,
        0xB1, 0x02, // Feature: multiplier (2 bits)
        0x75, 0x06, 0xB1, 0x03, // Feature: padding (6 bits)
        0x85, 0x02, // Input report 2: wheel, pan
        0x15, 0x81, 0x25, 0x7F, // Logical -127..127
        0x35, super::scroll::PHYSICAL_MIN as u8,
        0x45, super::scroll::PHYSICAL_MAX as u8,
        0x55, 0x0E, // Unit exponent -2: macOS scroll resolution 108
        0x75, 0x08, 0x95, 0x01,
        0x09, 0x38, 0x81, 0x06, // Relative Wheel
        0x05, 0x0C, 0x0A, 0x38, 0x02, 0x81, 0x06, // Relative Consumer AC Pan
        0xC0, // Logical collection
        0xC0, // End Collection
    ];

    HidDescriptor {
        protocol: 2,
        sub_class: 0,
        report_desc: ABS_MOUSE_DESC,
        report_len: 6,
        no_out_endpoint: true,
    }
}

fn relative_mouse() -> HidDescriptor {
    const REL_MOUSE_DESC: &[u8] = &[
        0x05, 0x01, // USAGE_PAGE (Generic Desktop)	  54
        0x09, 0x02, // USAGE (Mouse)
        0xa1, 0x01, // COLLECTION (Application)
        // Pointer and Physical are required by Apple Recovery
        0x09, 0x01, // USAGE (Pointer)
        0xa1, 0x00, // COLLECTION (Physical)
        // 8 Buttons
        0x05, 0x09, // USAGE_PAGE (Button)
        0x19, 0x01, // USAGE_MINIMUM (Button 1)
        0x29, 0x08, // USAGE_MAXIMUM (Button 8)
        0x15, 0x00, // LOGICAL_MINIMUM (0)
        0x25, 0x01, // LOGICAL_MAXIMUM (1)
        0x95, 0x08, // REPORT_COUNT (8)
        0x75, 0x01, // REPORT_SIZE (1)
        0x81, 0x02, // INPUT (Data,Var,Abs)
        // X, Y, Wheel
        0x05, 0x01, // USAGE_PAGE (Generic Desktop)
        0x09, 0x30, // USAGE (X)
        0x09, 0x31, // USAGE (Y)
        0x09, 0x38, // USAGE (Wheel)
        0x15, 0x81, // LOGICAL_MINIMUM (-127)
        0x25, 0x7f, // LOGICAL_MAXIMUM (127)
        0x75, 0x08, // REPORT_SIZE (8)
        0x95, 0x03, // REPORT_COUNT (3)
        0x81, 0x06, // INPUT (Data,Var,Rel)
        0xc0, //       End Collection (Physical)
        0xc0, //       End Collection
    ];

    HidDescriptor {
        protocol: 2,
        sub_class: 1,
        report_desc: REL_MOUSE_DESC,
        report_len: 4,
        no_out_endpoint: true,
    }
}
