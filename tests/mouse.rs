//! Integration test: boot the OS, move the mouse of QEMU and press
//! its button, and check that the OS sees the mouse where QEMU has
//! put it.
//!
//! Run with `cargo test --test mouse`. See tests/common/mod.rs for
//! how the test tells QEMU to move its mouse.
#![no_std]
#![no_main]

mod common;

use common::connect_qmp;
use common::move_mouse;
use common::set_left_button;
use core::panic::PanicInfo;
use core::time::Duration;
use wasabi::boot::run_system;
use wasabi::boot::setup_system;
use wasabi::executor::sleep;
use wasabi::executor::spawn_global;
use wasabi::gui::global_vram_resolutions;
use wasabi::input::GLOBAL_INPUT_MANAGER;
use wasabi::println;
use wasabi::qemu::exit_qemu;
use wasabi::qemu::QemuExitCode;
use wasabi::result::Result;
use wasabi::stack::run_on_os_stack;
use wasabi::uefi::EfiHandle;
use wasabi::uefi::EfiSystemTable;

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
        match mouse_test().await {
            Ok(()) => {
                println!("mouse: PASS");
                exit_qemu(QemuExitCode::Success);
            }
            Err(e) => {
                println!("mouse: FAIL ({e})");
                exit_qemu(QemuExitCode::Fail);
            }
        }
    });
    spawn_global(watchdog());
    run_system()
}

async fn mouse_test() -> Result<()> {
    connect_qmp().await?;
    // move_mouse() and set_left_button() return only after the OS has
    // seen the mouse at that pixel and the button in that state. The
    // corners show that the whole range of the tablet maps to the
    // whole screen.
    let (w, h) = global_vram_resolutions();
    for at in [(w - 1, h - 1), (0, 0), (w - 1, 0), (0, h - 1), (123, 45)] {
        move_mouse(at).await?;
    }
    for down in [true, false] {
        set_left_button(down).await?;
        // A press of the left button is not a press of the others,
        // and does not move the mouse.
        let mouse = GLOBAL_INPUT_MANAGER.current_mouse_state();
        if mouse.button.r() || mouse.button.c() {
            return Err("a button that was not pressed is down");
        }
        if (mouse.position.x, mouse.position.y) != (123, 45) {
            return Err("the mouse moved when the button changed");
        }
    }
    Ok(())
}

/// Safety net: if no verdict is reached in time (e.g. boot stalls), fail
/// rather than letting QEMU run forever and hang `cargo test`.
async fn watchdog() -> Result<()> {
    sleep(WATCHDOG).await;
    println!("mouse: FAIL (watchdog timeout)");
    exit_qemu(QemuExitCode::Fail);
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    wasabi::print::panic_print(format_args!("[mouse] PANIC: {info:?}\n"));
    exit_qemu(QemuExitCode::Fail);
}
