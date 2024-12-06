//! Boots the OS in QEMU and checks, from the outside, that it works
//! when a person uses it: this program writes to the serial port of
//! the OS, presses the keys of the keyboard and a button of the mouse
//! of QEMU, and reads what the OS prints to the serial port.
//!
//! Run with `cargo run` in this directory. scripts/check.sh does so
//! for every commit. A commit that changes what the OS does for its
//! user adds the steps that check it to run() below.

mod os;

use os::Os;
use os::Result;
use std::process::ExitCode;

fn run() -> Result<()> {
    let mut os = Os::boot()?;
    // The demo tasks of main.rs print for six seconds. The steps wait
    // for their last line, so that it does not come in the middle of
    // what a step waits for.
    os.expect("203 hpet.main_counter")?;
    // The OS logs the bytes that come to its serial port.
    os.send_to_serial("a")?;
    os.expect("serial input: 0x61 = Some('a')")?;
    // The driver of the USB tablet logs the reports of the tablet. The
    // first byte of a report has the buttons: the left one is bit 0.
    os.monitor("mouse_button 1")?;
    os.expect("[1, 0, 0, 0, 0, 0, 0, 0]: (Some(1), ")?;
    // The driver of the USB keyboard prints the chars of the keys that
    // go down.
    os.press_keys("wasabi")?;
    os.expect("wasabi")?;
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
