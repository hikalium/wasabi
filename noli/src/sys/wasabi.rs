//! The system calls on WasabiOS.
use crate::allocator::WaterMarkAllocator;
use crate::sys::api::MouseEvent;
use crate::sys::api::RawIpV4Addr;
use crate::sys::api::SystemApi;
use core::arch::asm;
use core::slice;

/// Runs the system call `func` of the OS and returns its result.
///
/// The number of the system call goes in RDX, the arguments in RSI,
/// RDI, R8, R9 and R10, and the result comes back in RAX. The OS
/// keeps every other register except RCX and R11, where the CPU puts
/// the address to return to and RFLAGS.
fn syscall(func: u64, args: [u64; 5]) -> u64 {
    let result;
    unsafe {
        asm!(
            "syscall",
            in("rdx") func,
            in("rsi") args[0],
            in("rdi") args[1],
            in("r8") args[2],
            in("r9") args[3],
            in("r10") args[4],
            out("rax") result,
            out("rcx") _,
            out("r11") _,
        )
    }
    result
}

pub struct Api;
impl SystemApi for Api {
    fn exit(code: u64) -> ! {
        syscall(0, [code, 0, 0, 0, 0]);
        unreachable!()
    }
    fn write_string(s: &str) -> u64 {
        syscall(1, [s.as_ptr() as u64, s.len() as u64, 0, 0, 0])
    }
    fn draw_point(x: i64, y: i64, color: u32) -> u64 {
        syscall(2, [x as u64, y as u64, color as u64, 0, 0])
    }
    fn noop() -> u64 {
        syscall(3, [0; 5])
    }
    fn read_key() -> Option<char> {
        char::from_u32(syscall(4, [0; 5]) as u32).filter(|c| *c != '\0')
    }
    fn get_mouse_cursor_info() -> Option<MouseEvent> {
        let mut event = MouseEvent::default();
        let ptr = &mut event as *mut MouseEvent as u64;
        (syscall(5, [ptr, 0, 0, 0, 0]) == 0).then_some(event)
    }
    fn get_args_region() -> Option<&'static [u8]> {
        let ptr = syscall(6, [0; 5]) as *const u8;
        if ptr.is_null() {
            return None;
        }
        // The bytes start with their own number. They stay where
        // they are until the app ends.
        let size = unsafe { (ptr as *const u64).read_unaligned() };
        Some(unsafe { slice::from_raw_parts(ptr, size as usize) })
    }
    fn nslookup(host: &str, result: &mut [RawIpV4Addr]) -> i64 {
        let (host, host_len) = (host.as_ptr() as u64, host.len() as u64);
        let (result, count) = (result.as_mut_ptr() as u64, result.len() as u64);
        syscall(7, [host, host_len, result, count, 0]) as i64
    }
    fn open_tcp_socket(ip: RawIpV4Addr, port: u16) -> i64 {
        let ip = u32::from_be_bytes(ip) as u64;
        syscall(8, [ip, port as u64, 0, 0, 0]) as i64
    }
    fn write_to_tcp_socket(handle: i64, buf: &[u8]) -> i64 {
        let (buf, len) = (buf.as_ptr() as u64, buf.len() as u64);
        syscall(9, [handle as u64, buf, len, 0, 0]) as i64
    }
    fn read_from_tcp_socket(handle: i64, buf: &mut [u8]) -> i64 {
        let (buf, len) = (buf.as_mut_ptr() as u64, buf.len() as u64);
        syscall(10, [handle as u64, buf, len, 0, 0]) as i64
    }
}

// The memory that an app can allocate while it runs. It is a part of
// the app that the file only gives the size of, so it does not make
// the file larger: the OS fills it with zeros when it loads the app.
const HEAP_SIZE: usize = 16 * 1024 * 1024;
#[global_allocator]
static ALLOCATOR: WaterMarkAllocator<HEAP_SIZE> = WaterMarkAllocator::new();

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    crate::println!("PANIC!!!");
    crate::println!("{info}");
    Api::exit(1)
}
