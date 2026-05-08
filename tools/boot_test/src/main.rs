//! Boots the OS in QEMU and checks, from the outside, that it works
//! when a person uses it: this program writes to the serial port of
//! the OS, presses the keys of the keyboard of QEMU, and reads what
//! the OS prints to the serial port.
//!
//! Run with `cargo run` in this directory. scripts/check.sh does so
//! for every commit. A commit that changes what the OS does for its
//! user adds the steps that check it to run() below.

mod os;

use os::Os;
use os::Result;
use std::process::ExitCode;

/// Tells if `bytes` are in the frames that QEMU has captured on its
/// network.
fn captured_frames_have(bytes: &[u8]) -> Result<bool> {
    let pcap = concat!(env!("CARGO_MANIFEST_DIR"), "/../../log/usbnet0.pcap");
    let captured = std::fs::read(pcap).map_err(|e| format!("{pcap}: {e}"))?;
    Ok(captured.windows(bytes.len()).any(|w| w == bytes))
}

fn run() -> Result<()> {
    let mut os = Os::boot()?;
    // The chars that come to the serial port go to a console, which
    // runs each line as a command. A terminal ends a line with CR, LF,
    // or both, and the console takes each of them as one Enter key.
    os.send_to_serial("cr\rlf\ncrlf\r\n")?;
    os.expect("Unknown command: cr\n")?;
    os.expect("Unknown command: lf\n")?;
    os.expect("Unknown command: crlf\n")?;
    // The uname command prints the name and the version of the OS.
    os.send_to_serial("uname\n")?;
    os.expect("WasabiOS 0.1.0")?;
    // The console shows the chars of the keys as they come. The
    // Backspace key takes the last char back. The Enter key ends the
    // line, and the console runs it as a command.
    os.press_keys("wasabix\x08\n")?;
    os.expect("Unknown command: wasabi\n")?;
    // The Up key brings the last line back. The console prints a
    // prompt when the command has finished.
    os.press_key("up")?;
    os.press_key("ret")?;
    os.expect("Unknown command: wasabi\n> ")?;
    os.press_keys("uname\n")?;
    os.expect("WasabiOS 0.1.0")?;
    // The ime command turns the IME on. While it is on, the console
    // turns romaji into kana as it comes. The first Enter key settles
    // the kana, and the second one runs the line.
    os.press_keys("ime on\n")?;
    os.press_keys("wasabi\n\n")?;
    os.expect("Unknown command: わさび\n")?;
    // The reboot command resets the machine, and the OS boots again.
    // r is the short name of the command.
    os.press_keys("r\n\n")?;
    os.expect("Rebooting...")?;
    os.wait_for_boot()?;
    // The class code of the xHC is read from the PCI bus.
    os.expect("(ClassCode Base:0C, Sub:03, ProgInt:30)")?;
    // The local APIC of the first CPU is on, as its MSR tells.
    os.expect("LocalApic { apic_global_enable: true, is_bsp: true, ")?;
    // The xHCI driver reads the names of the devices on its ports.
    os.expect("Some(\"QEMU USB NCM Network Device\")")?;
    os.expect("Some(\"QEMU USB Keyboard\")")?;
    os.expect("Some(\"QEMU USB Tablet\")")?;
    // The driver of the network adapter finds the NCM interface.
    os.expect_since_boot("IfaceDesc { num=0, alt=0, csp=0x02:0x0D:0x00 }")?;
    // ...and reads the MAC address that QEMU gave to the adapter.
    os.expect_since_boot("iMacAddress: \"525400123456\"")?;
    // ...and the NTB parameters. [ncm_1_1] Table 7-3: they are 28 bytes
    // long, and the bit 0 of the next field says 16-bit NTBs are there.
    os.expect_since_boot("ntbparams: [28, 0, 1, 0, ")?;
    // ...and selects the configuration 2, where the NCM interface is.
    os.expect_since_boot("config_value=2")?;
    // The adapter tells that the link is up, and its speed.
    os.expect_since_boot("NETWORK_CONNECTION: Connected")?;
    os.expect_since_boot("CONNECTION_SPEED_CHANGE: up = 1000000000 bps")?;
    // The adapter tells its addresses with an ARP packet, and QEMU
    // captures it on its network. In the packet, the IP address of the
    // sender, 10.0.2.15, follows its MAC address.
    os.expect_since_boot("NCM: sent gratuitous ARP for 10.0.2.15")?;
    let sender = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56, 10, 0, 2, 15];
    if !captured_frames_have(&sender)? {
        return Err("the ARP packet is not in log/usbnet0.pcap".to_string());
    }
    // The tablet tells the OS that its left button is pressed.
    os.press_keys("debug mouse on\n")?;
    os.monitor("mouse_button 1")?;
    os.expect("[1, 0, 0, 0, 0, 0]: ")?;
    os.monitor("mouse_button 0")?;
    os.press_keys("debug mouse off\n")?;
    // Ctrl+Space turns the IME on, and off again.
    os.press_key("ctrl-spc")?;
    os.press_keys("a\n")?;
    os.press_key("ctrl-spc")?;
    os.press_keys("\n")?;
    os.expect("Unknown command: あ")?;
    // A FullSpeed keyboard works too. The first keyboard is unplugged
    // so that QEMU sends the keys to this one, and this one takes the
    // port of the first.
    os.monitor("device_del /machine/peripheral-anon/device[1]")?;
    os.expect("Disconnected (slot ")?;
    os.monitor(
        "device_add usb-kbd,usb_version=1,port=1,id=full_speed_keyboard",
    )?;
    os.expect("updating max packet size to 8")?;
    os.press_keys("uname\n")?;
    os.expect("WasabiOS 0.1.0")?;
    // With no USB keyboard, QEMU sends the keys to its PS/2 keyboard.
    os.monitor("device_del full_speed_keyboard")?;
    os.press_keys("uname\n")?;
    os.expect("WasabiOS 0.1.0")?;
    // Ctrl+Space works there too.
    os.press_key("ctrl-spc")?;
    os.press_keys("a\n")?;
    os.press_key("ctrl-spc")?;
    os.press_keys("\n")?;
    os.expect("Unknown command: あ")?;
    Ok(())
}

fn main() -> ExitCode {
    // QEMU has quit when run() returns, so these lines come last.
    match run() {
        Ok(()) => {
            println!("\nboot_test: PASS");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("\nboot_test: FAIL: {e}");
            ExitCode::FAILURE
        }
    }
}
