#![no_std]
#![no_main]

#[no_mangle]
pub extern "C" fn entry() -> i64 {
    -42
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
