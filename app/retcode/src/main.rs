#![no_std]
#![no_main]

use core::arch::asm;

/// Asks the OS to end this app with `code`.
fn exit(code: i64) -> ! {
    // The number of the system call goes in RDX (0 is exit), and its
    // first argument in RSI.
    unsafe {
        asm!("syscall", in("rdx") 0u64, in("rsi") code, options(noreturn))
    }
}

#[no_mangle]
pub extern "C" fn entry() -> ! {
    exit(-42)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
