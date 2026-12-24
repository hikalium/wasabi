//! Integration test: boot the OS, start the `window` app from the
//! console, and check on the screen what the app drew with the window
//! of noli.
//!
//! Run with `cargo test --test window_app`. The unit tests cannot do
//! this, because they run without a screen.
#![no_std]
#![no_main]

use core::panic::PanicInfo;
use core::time::Duration;
use wasabi::boot::run_system;
use wasabi::boot::setup_system;
use wasabi::executor::sleep;
use wasabi::executor::spawn_global;
use wasabi::graphics::Bitmap;
use wasabi::gui::global_vram_resolutions;
use wasabi::gui::GLOBAL_VRAM;
use wasabi::input::KeyInput;
use wasabi::input::GLOBAL_INPUT_MANAGER;
use wasabi::keyboard::KeyEvent;
use wasabi::println;
use wasabi::qemu::exit_qemu;
use wasabi::qemu::QemuExitCode;
use wasabi::result::Result;
use wasabi::stack::run_on_os_stack;
use wasabi::uefi::EfiHandle;
use wasabi::uefi::EfiSystemTable;

/// Absolute upper bound on the whole test, in case something stalls before
/// a verdict is produced.
const WATCHDOG: Duration = Duration::from_secs(30);

// Where the app puts its window on the screen, and how large it is.
const LEFT: i64 = 100;
const TOP: i64 = 100;
const WIDTH: i64 = 320;
const HEIGHT: i64 = 200;
// The height of the title bar that noli draws.
const TITLE_BAR_HEIGHT: i64 = 24;

const WHITE: u32 = 0xffffff;
const DARKBLUE: u32 = 0x00008b;
const LIGHTGREY: u32 = 0xd3d3d3;
const GREY: u32 = 0x808080;
const BLUE: u32 = 0x0000ff;
const RED: u32 = 0xff0000;

#[no_mangle]
fn efi_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) {
    // This runs on the stack of the firmware, which is small.
    run_on_os_stack(|| os_main(image_handle, efi_system_table))
}

fn os_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) -> ! {
    // Hold the GDT/IDT for the life of the OS (see boot::setup_system docs):
    // run_system() never returns, so this named binding lives forever.
    let _descriptor_tables = setup_system(image_handle, efi_system_table);
    spawn_global(window_app_test());
    spawn_global(watchdog());
    run_system()
}

/// Returns the color at (x, y) of the window, where (0, 0) is the top
/// left corner of its title bar.
fn pixel_of_window(x: i64, y: i64) -> Option<u32> {
    let mut screen = GLOBAL_VRAM.lock();
    screen.pixel_at_mut(LEFT + x, TOP + y).map(|pixel| *pixel)
}

/// Returns how many pixels of `color` the `w` x `h` area at (x, y) of
/// the window has.
fn count_pixels(color: u32, x: i64, y: i64, w: i64, h: i64) -> usize {
    (y..y + h)
        .flat_map(|y| (x..x + w).map(move |x| (x, y)))
        .filter(|(x, y)| pixel_of_window(*x, *y) == Some(color))
        .count()
}

async fn window_app_test() -> Result<()> {
    // The area under the title bar starts at this y of the window.
    const CONTENT: i64 = TITLE_BAR_HEIGHT;
    // Type the name of the app and Enter, as a user does. The
    // messages of the boot may still be coming: they go to the
    // console at the bottom of the screen, not to where the window
    // is.
    for c in "window".chars() {
        GLOBAL_INPUT_MANAGER.push_key_input(KeyInput::Down(KeyEvent::Char(c)));
    }
    GLOBAL_INPUT_MANAGER.push_key_input(KeyInput::Down(KeyEvent::Enter));
    // The app draws the whole window at once and then waits for a
    // key, which lets this task run. So the window is complete when
    // its first pixel is there.
    while pixel_of_window(0, 0) != Some(DARKBLUE) {
        sleep(Duration::from_millis(100)).await;
    }
    // As many lines as the screen has from its top to its bottom.
    // The console keeps to the lines at the bottom of the screen, so
    // none of them lands on the window: the checks below would see
    // the row that a line has cleared.
    let (_, screen_height) = global_vram_resolutions();
    for i in 0..screen_height / 16 {
        println!("window_app: line {i} printed with the window shown");
    }
    for (what, x, y, expected) in [
        (
            "the right end of the title bar",
            WIDTH - 1,
            CONTENT - 1,
            DARKBLUE,
        ),
        ("the close button", WIDTH - 21, 5, GREY),
        ("the toolbar", WIDTH - 1, CONTENT, LIGHTGREY),
        ("the line under the toolbar", 0, CONTENT + 26, GREY),
        ("the left end of the underline", 5, CONTENT + 51, BLUE),
        ("the right end of the underline", 53, CONTENT + 51, BLUE),
        ("the area under the toolbar", 0, CONTENT + 27, WHITE),
        ("the bottom right corner", WIDTH - 1, HEIGHT - 1, WHITE),
    ] {
        let actual = pixel_of_window(x, y);
        if actual != Some(expected) {
            println!(
                "window_app: FAIL ({what} at ({x}, {y}): \
                {actual:x?}, not {expected:x})"
            );
            exit_qemu(QemuExitCode::Fail);
        }
    }
    // Nothing of the window is out of its place.
    for (x, y) in [(-1, 0), (0, -1), (WIDTH, 0), (0, HEIGHT)] {
        let actual = pixel_of_window(x, y);
        if actual == Some(DARKBLUE) {
            println!("window_app: FAIL (({x}, {y}) is {actual:x?})");
            exit_qemu(QemuExitCode::Fail);
        }
    }
    // The string in the largest size is where the app put it: three
    // times the font of 8x16 pixels, 6 characters, from (5, 100). A
    // pixel of the font is 3x3 pixels there.
    let red_in = count_pixels(RED, 5, CONTENT + 100, 8 * 3 * 6, 16 * 3);
    let red = count_pixels(RED, 0, 0, WIDTH, HEIGHT);
    if red_in == 0 || red_in != red || red_in % 9 != 0 {
        println!("window_app: FAIL ({red_in} of {red} red pixels)");
        exit_qemu(QemuExitCode::Fail);
    }
    println!("window_app: PASS");
    exit_qemu(QemuExitCode::Success);
}

/// Safety net: if no verdict is reached in time (e.g. boot stalls), fail
/// rather than letting QEMU run forever and hang `cargo test`.
async fn watchdog() -> Result<()> {
    sleep(WATCHDOG).await;
    println!("window_app: FAIL (watchdog timeout)");
    exit_qemu(QemuExitCode::Fail);
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    wasabi::print::panic_print(format_args!("[window_app] PANIC: {info:?}\n"));
    exit_qemu(QemuExitCode::Fail);
}
