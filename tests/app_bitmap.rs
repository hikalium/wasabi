//! Integration test: boot the OS, run the bitmap app, and check what
//! it has drawn on the screen.
//!
//! Run with `cargo test --test app_bitmap`. The unit tests of noli
//! check the pixels of a bitmap in the memory of the host. This test
//! boots the whole OS and sees that a bitmap which an app has drawn
//! on arrives at the right place of the screen.
//!
//! As tests/app_draw.rs does, the test runs the app by itself and not
//! from the console.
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

const WHITE: u32 = 0xffffff;
const BLACK: u32 = 0x000000;
const RED: u32 = 0xff0000;
const GREEN: u32 = 0x00ff00;
const BLUE: u32 = 0x0000ff;

// Where app/bitmap/src/main.rs puts its picture, and its size.
const LEFT: i64 = 100;
const TOP: i64 = 100;
const WIDTH: i64 = 240;
const HEIGHT: i64 = 192;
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
    spawn_global(app_bitmap_test());
    spawn_global(watchdog());
    run_system()
}

/// The colors of the picture and of the pixels right around it. A
/// pixel is at (x, y) of the picture, which is -1 or the size for the
/// pixels around it.
struct Pixels(Vec<u32>);
impl Pixels {
    /// Reads the pixels from the screen. The pixel format of the
    /// screen has a byte that is not a color, so only the lower 24
    /// bits count.
    fn read() -> Result<Self> {
        let mut screen = GLOBAL_VRAM.lock();
        let mut pixels = Vec::new();
        for y in TOP - 1..=TOP + HEIGHT {
            for x in LEFT - 1..=LEFT + WIDTH {
                let pixel =
                    screen.pixel_at_mut(x, y).ok_or("out of the screen")?;
                pixels.push(*pixel & 0xffffff);
            }
        }
        Ok(Self(pixels))
    }
    fn at(&self, x: i64, y: i64) -> u32 {
        self.0[((y + 1) * (WIDTH + 2) + x + 1) as usize]
    }
    /// Returns how many pixels of the `w` x `h` area at (x, y) have
    /// `color`.
    fn count(&self, color: u32, x: i64, y: i64, w: i64, h: i64) -> i64 {
        let mut count = 0;
        for y in y..y + h {
            for x in x..x + w {
                if self.at(x, y) == color {
                    count += 1;
                }
            }
        }
        count
    }
}

fn check_shapes(pixels: &Pixels) -> Result<()> {
    // The square is filled, and no other pixel is blue.
    if pixels.count(BLUE, 10, 10, 60, 60) != 60 * 60
        || pixels.count(BLUE, 0, 0, WIDTH, HEIGHT) != 60 * 60
    {
        return Err("the blue square is not as it should be");
    }
    for (x, y, color) in [
        (0, 0, WHITE),
        (WIDTH - 1, HEIGHT - 1, WHITE),
        // Both ends of the three lines
        (80, 10, RED),
        (140, 70, RED),
        (140, 10, GREEN),
        (80, 70, GREEN),
        (150, 10, BLACK),
        (160, 70, BLACK),
        // Where the red line and the green line cross. The green one
        // was drawn later.
        (110, 40, GREEN),
    ] {
        if pixels.at(x, y) != color {
            println!(
                "app_bitmap: pixel ({x}, {y}) is {:#08X}",
                pixels.at(x, y)
            );
            return Err("unexpected color");
        }
    }
    // The steep line has a pixel in every row that it goes through.
    for y in 10..=70 {
        if pixels.count(BLACK, 150, y, 11, 1) == 0 {
            return Err("the steep line has a gap");
        }
    }
    Ok(())
}

/// The three strings have the same characters, so the larger ones
/// have 4 and 9 times as many pixels as the first one.
fn check_strings(pixels: &Pixels) -> Result<()> {
    let count = pixels.count(BLACK, 10, 80, 8 * 8, 16);
    if count == 0 {
        return Err("no string");
    }
    if pixels.count(BLACK, 0, 80, WIDTH, 16) != count
        || pixels.count(BLACK, 10, 100, 8 * 16, 32) != count * 4
        || pixels.count(BLACK, 0, 96, WIDTH, 40) != count * 4
        || pixels.count(BLACK, 10, 136, 8 * 24, 48) != count * 9
        || pixels.count(BLACK, 0, 136, WIDTH, 56) != count * 9
    {
        return Err("the strings do not have the pixels that they should");
    }
    Ok(())
}

/// Runs the bitmap app and checks the screen. No other task runs
/// between the two reads of the screen: the app makes no system call
/// that lets the OS do its own work, and this task does not await in
/// between.
fn run_and_check() -> Result<()> {
    let before = Pixels::read()?;
    let file = find_root_file("bitmap").ok_or("bitmap is not in the volume")?;
    let app = LoadedApp::load(file.data())?;
    if app.run()? != AppExit::Exited(0) {
        return Err("bitmap did not exit with 0");
    }
    let after = Pixels::read()?;
    // The app must leave the pixels around the picture as they were.
    for y in -1..=HEIGHT {
        for x in -1..=WIDTH {
            let in_picture =
                (0..WIDTH).contains(&x) && (0..HEIGHT).contains(&y);
            if !in_picture && after.at(x, y) != before.at(x, y) {
                return Err("a pixel out of the picture has changed");
            }
        }
    }
    check_shapes(&after)?;
    check_strings(&after)
}

async fn app_bitmap_test() -> Result<()> {
    match run_and_check() {
        Ok(()) => {
            println!("app_bitmap: PASS");
            exit_qemu(QemuExitCode::Success);
        }
        Err(e) => {
            println!("app_bitmap: FAIL ({e})");
            exit_qemu(QemuExitCode::Fail);
        }
    }
}

/// Safety net: if no verdict is reached in time (e.g. boot stalls), fail
/// rather than letting QEMU run forever and hang `cargo test`.
async fn watchdog() -> Result<()> {
    sleep(WATCHDOG).await;
    println!("app_bitmap: FAIL (watchdog timeout)");
    exit_qemu(QemuExitCode::Fail);
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    wasabi::print::panic_print(format_args!("[app_bitmap] PANIC: {info:?}\n"));
    exit_qemu(QemuExitCode::Fail);
}
