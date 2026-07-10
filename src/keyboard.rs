extern crate alloc;

use crate::cui::Console;
use crate::executor::spawn_global;
use crate::result::Result;
use crate::usb::*;
use crate::xhci::Controller;
use crate::xhci::TransferRing;
use alloc::collections::BTreeSet;
use alloc::rc::Rc;
use alloc::vec::Vec;

#[derive(Debug, PartialEq, Eq)]
pub enum KeyEvent {
    None,
    Char(char),
    Unknown(u8),
    CursorDown,
    CursorLeft,
    CursorRight,
    CursorUp,
    CtrlLeft,
    ShiftLeft,
    Enter,
}
impl KeyEvent {
    pub fn from_usb_key_id(usage_id: u8) -> Self {
        match usage_id {
            0 => KeyEvent::None,
            4..=29 => KeyEvent::Char((b'a' + usage_id - 4) as char),
            30..=39 => KeyEvent::Char((b'0' + (usage_id + 1) % 10) as char),
            40 => KeyEvent::Enter,
            42 => KeyEvent::Char(0x08 as char),
            44 => KeyEvent::Char(' '),
            45 => KeyEvent::Char('-'),
            51 => KeyEvent::Char(':'),
            54 => KeyEvent::Char(','),
            55 => KeyEvent::Char('.'),
            56 => KeyEvent::Char('/'),
            79 => KeyEvent::CursorRight,
            80 => KeyEvent::CursorLeft,
            81 => KeyEvent::CursorDown,
            82 => KeyEvent::CursorUp,
            _ => KeyEvent::Unknown(usage_id),
        }
    }
    pub fn to_char(&self) -> Option<char> {
        match self {
            KeyEvent::Char(c) => Some(*c),
            KeyEvent::Enter => Some('\n'),
            _ => None,
        }
    }
}

pub struct UsbKeyboardDriver;
impl UsbDeviceDriver for UsbKeyboardDriver {
    fn is_compatible(
        &self,
        descriptors: &[UsbDescriptor],
        _device_descriptor: &UsbDeviceDescriptor,
    ) -> bool {
        pick_interface_with_triple(descriptors, (3, 1, 1)).is_some()
    }
    fn start(
        &self,
        xhc: Rc<Controller>,
        _port: usize,
        slot: u8,
        mut ctrl_ep_ring: TransferRing,
        descriptors: Vec<UsbDescriptor>,
        _device_descriptor: &UsbDeviceDescriptor,
    ) {
        spawn_global(async move {
            start_usb_keyboard(&xhc, slot, &mut ctrl_ep_ring, &descriptors)
                .await
        });
    }
}

#[test_case]
fn keyboard_driver_takes_a_boot_keyboard_interface() {
    // What the usb-kbd device of QEMU returns as its configuration. Its
    // interface is of the HID class (3), the boot subclass (1) and the
    // keyboard protocol (1).
    let keyboard: Vec<UsbDescriptor> = DescriptorIterator::new(&[
        9, 2, 34, 0, 1, 1, 8, 0xa0, 50, // Config
        9, 4, 0, 0, 1, 3, 1, 1, 0, // Interface
        9, 0x21, 0x11, 0x01, 0, 1, 0x22, 63, 0, // HID
        7, 5, 0x81, 3, 8, 0, 7, // Endpoint
    ])
    .collect();
    let device = UsbDeviceDescriptor::default();
    assert!(UsbKeyboardDriver.is_compatible(&keyboard, &device));
    // The usb-tablet device of QEMU is of the HID class as well, but
    // its subclass and protocol are zero.
    let tablet: Vec<UsbDescriptor> = DescriptorIterator::new(&[
        9, 2, 34, 0, 1, 1, 7, 0xa0, 50, // Config
        9, 4, 0, 0, 1, 3, 0, 0, 0, // Interface
        9, 0x21, 0x01, 0x00, 0, 1, 0x22, 74, 0, // HID
        7, 5, 0x81, 3, 8, 0, 4, // Endpoint
    ])
    .collect();
    assert!(!UsbKeyboardDriver.is_compatible(&tablet, &device));
}

pub async fn start_usb_keyboard(
    xhc: &Rc<Controller>,
    slot: u8,
    ctrl_ep_ring: &mut TransferRing,
    descriptors: &[UsbDescriptor],
) -> Result<()> {
    let (config_desc, interface_desc, _) =
        pick_interface_with_triple(descriptors, (3, 1, 1))
            .ok_or("No USB KBD Boot interface found")?;
    xhc.request_set_config(slot, ctrl_ep_ring, config_desc.config_value())
        .await?;
    xhc.request_set_interface(
        slot,
        ctrl_ep_ring,
        interface_desc.interface_number,
        interface_desc.alt_setting,
    )
    .await?;
    xhc.request_set_protocol(
        slot,
        ctrl_ep_ring,
        interface_desc.interface_number,
        UsbHidProtocol::BootProtocol as u8,
    )
    .await?;
    let mut prev_pressed = BTreeSet::new();
    let mut prev_shift = false;
    let mut console = Console::default();
    loop {
        let (shift, pressed) = {
            let report = request_hid_report(xhc, slot, ctrl_ep_ring).await?;
            // Modifier bits of a boot-protocol report: 1 left Shift,
            // 5 right Shift. Either Shift is reported as ShiftLeft.
            const SHIFT: u8 = 1 << 1 | 1 << 5;
            let modifier = report.first().copied().unwrap_or(0);
            (
                modifier & SHIFT != 0,
                BTreeSet::from_iter(
                    report.into_iter().skip(2).filter(|id| *id != 0),
                ),
            )
        };
        if shift && !prev_shift {
            console.handle_key_down(KeyEvent::ShiftLeft);
        } else if prev_shift && !shift {
            console.handle_key_up(KeyEvent::ShiftLeft);
        }
        prev_shift = shift;
        let diff = pressed.symmetric_difference(&prev_pressed);
        for id in diff {
            let e = KeyEvent::from_usb_key_id(*id);
            if pressed.contains(id) {
                console.handle_key_down(e);
            }
        }
        prev_pressed = pressed;
    }
}
