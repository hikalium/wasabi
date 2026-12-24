//! The system calls of WasabiOS.
use core::arch::asm;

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

pub const MOUSE_BUTTON_L: u64 = 1 << 0;
pub const MOUSE_BUTTON_C: u64 = 1 << 1;
pub const MOUSE_BUTTON_R: u64 = 1 << 2;

/// Which buttons of the mouse are down.
#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct MouseButtonState(u64);
impl MouseButtonState {
    pub fn l(self) -> bool {
        self.0 & MOUSE_BUTTON_L != 0
    }
    pub fn c(self) -> bool {
        self.0 & MOUSE_BUTTON_C != 0
    }
    pub fn r(self) -> bool {
        self.0 & MOUSE_BUTTON_R != 0
    }
}

/// Where the mouse is, in pixels from the top left of the screen.
#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct PointerPosition {
    pub x: i64,
    pub y: i64,
}

/// The state of the mouse, laid out as the OS writes it.
#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct MouseEvent {
    pub button: MouseButtonState,
    pub position: PointerPosition,
}

/// The system calls, as functions.
pub struct Api;
impl Api {
    /// Ends the app with `code`.
    pub fn exit(code: u64) -> ! {
        syscall(0, [code, 0, 0, 0, 0]);
        unreachable!()
    }
    /// Writes `s` to the console.
    pub fn write_string(s: &str) -> u64 {
        syscall(1, [s.as_ptr() as u64, s.len() as u64, 0, 0, 0])
    }
    /// Draws a point of `color` (0xRRGGBB) at (x, y) of the screen.
    /// Returns 0 when the point is on the screen.
    pub fn draw_point(x: i64, y: i64, color: u32) -> u64 {
        syscall(2, [x as u64, y as u64, color as u64, 0, 0])
    }
    /// Returns a character that was typed, or None when there is
    /// none yet. The OS does its own work in the meantime.
    pub fn read_key() -> Option<char> {
        char::from_u32(syscall(4, [0; 5]) as u32).filter(|c| *c != '\0')
    }
    /// Returns the state of the mouse when it has changed since the
    /// last call. The OS does its own work in the meantime.
    pub fn get_mouse_cursor_info() -> Option<MouseEvent> {
        let mut event = MouseEvent::default();
        let ptr = &mut event as *mut MouseEvent as u64;
        (syscall(5, [ptr, 0, 0, 0, 0]) == 0).then_some(event)
    }
}

/// What the main function of an app may return: nothing, or the code
/// to end with.
pub trait MainReturn {
    fn as_exit_code(&self) -> u64;
}
impl MainReturn for () {
    fn as_exit_code(&self) -> u64 {
        0
    }
}
impl MainReturn for u64 {
    fn as_exit_code(&self) -> u64 {
        *self
    }
}

/// Makes `main` the function that the app starts from. The OS jumps
/// to the function named `entry`, which has nowhere to return to: it
/// calls `main` and ends the app with what `main` returns.
#[macro_export]
macro_rules! entry_point {
    ($main:path) => {
        #[no_mangle]
        pub extern "C" fn entry() -> ! {
            let code = $crate::sys::MainReturn::as_exit_code(&$main());
            $crate::sys::Api::exit(code)
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    crate::println!("PANIC!!!");
    crate::println!("{info}");
    Api::exit(1)
}
