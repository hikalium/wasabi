//! Boots the OS in QEMU and checks, from the outside, that it works
//! when a person uses it: this program reads what the OS prints to
//! its serial port.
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
    // The OS has left the firmware behind and runs its tasks.
    os.expect("Started to monitor serial port")?;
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
