#![no_std]
#![no_main]

use core::arch::asm;

/// Runs the system call `func` of the OS with two arguments, and
/// returns its result.
fn syscall(func: u64, arg1: u64, arg2: u64) -> u64 {
    let result;
    unsafe {
        asm!(
            "syscall",
            in("rdx") func,
            in("rsi") arg1,
            in("rdi") arg2,
            out("rax") result,
            // The CPU keeps here where to return and RFLAGS.
            out("rcx") _,
            out("r11") _,
        )
    }
    result
}

fn exit(code: i64) -> ! {
    syscall(0, code as u64, 0);
    unreachable!()
}

fn print(s: &str) {
    syscall(1, s.as_ptr() as u64, s.len() as u64);
}

#[no_mangle]
pub extern "C" fn entry() -> ! {
    print("Hello, world!\n");
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(1)
}
