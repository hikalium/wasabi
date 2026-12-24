//! Integration test: boot the OS, run the draw app, and check every
//! pixel that it has drawn.
//!
//! Run with `cargo test --test app_draw`. The unit tests run the apps
//! too, but under a minimal boot that has no screen: draw_point fails
//! there. This test boots the whole OS, so the points that the app
//! asks for with the system call reach the frame buffer, where the
//! test reads them back.
//!
//! The test runs the app by itself and not from the console: the
//! console prints a line when an app ends, and that clears a row of
//! the screen that may cross the square.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::panic::PanicInfo;
use core::time::Duration;
use wasabi::app::LoadedApp;
use wasabi::boot::run_system;
use wasabi::boot::setup_system;
use wasabi::executor::sleep;
use wasabi::executor::spawn_global;
use wasabi::fs::find_root_file;
use wasabi::graphics::Bitmap;
use wasabi::gui::GLOBAL_VRAM;
use wasabi::println;
use wasabi::qemu::exit_qemu;
use wasabi::qemu::QemuExitCode;
use wasabi::result::Result;
use wasabi::stack::run_on_os_stack;
use wasabi::uefi::EfiHandle;
use wasabi::uefi::EfiSystemTable;
use wasabi::x86::AppExit;

// The square that app/draw/src/main.rs fills: red grows to the right
// and green grows downward.
const LEFT: i64 = 960;
const TOP: i64 = 64;
const SIZE: i64 = 256;
/// Absolute upper bound on the whole test, in case something stalls before
/// a verdict is produced.
const WATCHDOG: Duration = Duration::from_secs(30);

#[no_mangle]
fn efi_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) {
    // This runs on the stack of the firmware, which is small.
    run_on_os_stack(|| os_main(image_handle, efi_system_table))
}

fn os_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) -> ! {
    // Hold the GDT/IDT for the life of the OS (see boot::setup_system docs):
    // run_system() never returns, so this named binding lives forever.
    let _descriptor_tables = setup_system(image_handle, efi_system_table);
    spawn_global(app_draw_test());
    spawn_global(watchdog());
    run_system()
}

/// The colors of the square and of the pixels right around it, from
/// the top left to the bottom right. The pixel format of the screen
/// has a byte that is not a color, so only the lower 24 bits count.
fn read_pixels() -> Result<Vec<u32>> {
    let mut screen = GLOBAL_VRAM.lock();
    let mut pixels = Vec::new();
    for y in TOP - 1..=TOP + SIZE {
        for x in LEFT - 1..=LEFT + SIZE {
            let pixel = screen.pixel_at_mut(x, y).ok_or("out of the screen")?;
            pixels.push(*pixel & 0xffffff);
        }
    }
    Ok(pixels)
}

/// Runs the draw app and compares the screen with what the app is
/// written to draw. No other task runs between the two reads of the
/// screen: the app makes no system call that lets the OS do its own
/// work, and this task does not await in between.
fn run_and_check() -> Result<()> {
    let before = read_pixels()?;
    let file = find_root_file("draw").ok_or("draw is not in the volume")?;
    let app = LoadedApp::load(file.data())?;
    if app.run()? != AppExit::Exited(0) {
        return Err("draw did not exit with 0");
    }
    let after = read_pixels()?;
    let mut pixels = before.iter().zip(after.iter());
    for y in -1..=SIZE {
        for x in -1..=SIZE {
            let (before, after) = pixels.next().ok_or("too few pixels")?;
            let in_square = (0..SIZE).contains(&x) && (0..SIZE).contains(&y);
            let expected = if in_square {
                (x as u32) << 16 | (y as u32) << 8
            } else {
                // The app must leave the pixels around the square
                // as they were.
                *before
            };
            if *after != expected {
                println!(
                    "app_draw: pixel ({}, {}) is {after:#08X}, \
                     expected {expected:#08X}",
                    LEFT + x,
                    TOP + y,
                );
                return Err("unexpected color");
            }
        }
    }
    Ok(())
}

async fn app_draw_test() -> Result<()> {
    match run_and_check() {
        Ok(()) => {
            println!("app_draw: PASS");
            exit_qemu(QemuExitCode::Success);
        }
        Err(e) => {
            println!("app_draw: FAIL ({e})");
            exit_qemu(QemuExitCode::Fail);
        }
    }
}

/// Safety net: if no verdict is reached in time (e.g. boot stalls), fail
/// rather than letting QEMU run forever and hang `cargo test`.
async fn watchdog() -> Result<()> {
    sleep(WATCHDOG).await;
    println!("app_draw: FAIL (watchdog timeout)");
    exit_qemu(QemuExitCode::Fail);
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    wasabi::print::panic_print(format_args!("[app_draw] PANIC: {info:?}\n"));
    exit_qemu(QemuExitCode::Fail);
}
