//! Integration test: boot the OS, start the paint app from the
//! console, drag the mouse of QEMU, and check the pixels that the app
//! has drawn.
//!
//! Run with `cargo test --test app_paint`. See tests/common/mod.rs for
//! how the test tells QEMU to move its mouse.
#![no_std]
#![no_main]

extern crate alloc;

mod common;

use alloc::vec::Vec;
use common::connect_qmp;
use common::move_mouse;
use common::set_left_button;
use common::wait_until;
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
use wasabi::print::cursor_position;
use wasabi::println;
use wasabi::qemu::exit_qemu;
use wasabi::qemu::QemuExitCode;
use wasabi::result::Result;
use wasabi::stack::run_on_os_stack;
use wasabi::uefi::EfiHandle;
use wasabi::uefi::EfiSystemTable;

/// The color that app/paint/src/main.rs draws with.
const PAINT_COLOR: u32 = 0xffff00;
/// Absolute upper bound on the whole test, in case something stalls before
/// a verdict is produced.
const WATCHDOG: Duration = Duration::from_secs(60);

#[no_mangle]
fn efi_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) {
    // This runs on the stack of the firmware, which is small.
    run_on_os_stack(|| os_main(image_handle, efi_system_table))
}

fn os_main(image_handle: EfiHandle, efi_system_table: &EfiSystemTable) -> ! {
    // Hold the GDT/IDT for the life of the OS (see boot::setup_system docs):
    // run_system() never returns, so this named binding lives forever.
    let _descriptor_tables = setup_system(image_handle, efi_system_table);
    spawn_global(async {
        match app_paint_test().await {
            Ok(()) => {
                println!("app_paint: PASS");
                exit_qemu(QemuExitCode::Success);
            }
            Err(e) => {
                println!("app_paint: FAIL ({e})");
                exit_qemu(QemuExitCode::Fail);
            }
        }
    });
    spawn_global(watchdog());
    run_system()
}

/// Types `text` the way the serial port does: as keys that went down.
fn type_keys(text: &str) {
    for c in text.chars() {
        let key = match c {
            '\n' => KeyEvent::Enter,
            c => KeyEvent::Char(c),
        };
        GLOBAL_INPUT_MANAGER.push_key_input(KeyInput::Down(key));
    }
}

/// A part of the screen: the pixels from (left, top) up to, and not
/// including, (right, bottom).
#[derive(Clone, Copy)]
struct Area {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

/// The pixels of `area` that have the color of the app, from the top
/// left to the bottom right.
fn painted_points(area: Area) -> Vec<(i64, i64)> {
    let mut screen = GLOBAL_VRAM.lock();
    let mut points = Vec::new();
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            // The pixel format of the screen has a byte that is not
            // a color.
            let color = screen.pixel_at_mut(x, y).map(|p| *p & 0xffffff);
            if color == Some(PAINT_COLOR) {
                points.push((x, y));
            }
        }
    }
    points
}

fn is_painted((x, y): (i64, i64)) -> bool {
    let area = Area {
        left: x,
        top: y,
        right: x + 1,
        bottom: y + 1,
    };
    !painted_points(area).is_empty()
}

/// The points that the app draws for a move of the mouse from `from`
/// to `to` with the button down, as app/paint/src/main.rs does it.
fn points_of_line(from: (i64, i64), to: (i64, i64)) -> Vec<(i64, i64)> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let steps = dx.abs().max(dy.abs()).max(1);
    (0..=steps)
        .map(|i| (from.0 + dx * i / steps, from.1 + dy * i / steps))
        .collect()
}

/// Checks that the app has painted the points of `expected` in `area`
/// and no other pixel.
fn check_painted(area: Area, expected: &[(i64, i64)]) -> Result<()> {
    let mut expected = expected.to_vec();
    expected.sort_by_key(|&(x, y)| (y, x));
    expected.dedup();
    let painted = painted_points(area);
    if painted != expected {
        println!("app_paint: painted  {painted:?}");
        println!("app_paint: expected {expected:?}");
        return Err("the app did not draw what was expected");
    }
    Ok(())
}

async fn app_paint_test() -> Result<()> {
    connect_qmp().await?;

    // Lines printed in the meantime clear the rows that they are
    // printed on. Use the half of the screen that printing reaches
    // later: it goes downward and comes back to the top at the bottom.
    let (w, h) = global_vram_resolutions();
    let top = ((cursor_position().1 + h / 2) % h).min(h - 200);
    let left = w / 2;
    let area = Area {
        left,
        top,
        right: left + 300,
        bottom: top + 200,
    };
    let a = (left + 40, top + 40);
    let b = (left + 160, top + 85);
    let c = (left + 240, top + 40);
    let d = (left + 80, top + 150);
    check_painted(area, &[])?;

    // Come to a with the button up, start the app the way a person
    // does at the console, and press the button: one point.
    move_mouse(a).await?;
    type_keys("paint\n");
    set_left_button(true).await?;
    wait_until(|| is_painted(a), "no point where the button went down").await?;
    check_painted(area, &[a])?;

    // Drag to b: a line from a to b.
    move_mouse(b).await?;
    wait_until(|| is_painted(b), "no line to where the mouse was dragged")
        .await?;
    let mut expected = points_of_line(a, b);
    check_painted(area, &expected)?;

    // Move to c with the button up, and press it there: only a point
    // at c, and no line from b to c. The app reads the mouse again and
    // again, so it has seen the mouse at c with the button up before
    // the press comes to the OS.
    set_left_button(false).await?;
    move_mouse(c).await?;
    set_left_button(true).await?;
    wait_until(|| is_painted(c), "no point where the button went down").await?;
    expected.push(c);
    check_painted(area, &expected)?;

    // q ends the app. After that nothing draws along the mouse.
    set_left_button(false).await?;
    type_keys("q");
    move_mouse(d).await?;
    set_left_button(true).await?;
    move_mouse(a).await?;
    sleep(Duration::from_millis(500)).await;
    check_painted(area, &expected)
}

/// Safety net: if no verdict is reached in time (e.g. boot stalls), fail
/// rather than letting QEMU run forever and hang `cargo test`.
async fn watchdog() -> Result<()> {
    sleep(WATCHDOG).await;
    println!("app_paint: FAIL (watchdog timeout)");
    exit_qemu(QemuExitCode::Fail);
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    wasabi::print::panic_print(format_args!("[app_paint] PANIC: {info:?}\n"));
    exit_qemu(QemuExitCode::Fail);
}
