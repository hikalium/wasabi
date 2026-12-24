#![no_std]
#![no_main]

use core::arch::asm;

/// Runs the system call `func` of the OS with three arguments, and
/// returns its result.
fn syscall(func: u64, arg1: u64, arg2: u64, arg3: u64) -> u64 {
    let result;
    unsafe {
        asm!(
            "syscall",
            in("rdx") func,
            in("rsi") arg1,
            in("rdi") arg2,
            in("r8") arg3,
            out("rax") result,
            // The CPU keeps here where to return and RFLAGS.
            out("rcx") _,
            out("r11") _,
        )
    }
    result
}

fn exit(code: i64) -> ! {
    syscall(0, code as u64, 0, 0);
    unreachable!()
}

/// Draws a point of `color` (0xRRGGBB) at (x, y) of the screen.
fn draw_point(x: i64, y: i64, color: u32) -> bool {
    syscall(2, x as u64, y as u64, color as u64) == 0
}

#[no_mangle]
pub extern "C" fn entry() -> ! {
    // A square in which red grows to the right and green grows
    // downward.
    const LEFT: i64 = 960;
    const TOP: i64 = 64;
    for y in 0..256 {
        for x in 0..256 {
            let color = (x as u32) << 16 | (y as u32) << 8;
            if !draw_point(LEFT + x, TOP + y, color) {
                exit(1)
            }
        }
    }
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(1)
}
