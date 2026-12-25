use crate::app::args_region;
use crate::app::exit_current_app;
use crate::app::yield_to_os;
use crate::error;
use crate::graphics::draw_point;
use crate::gui::GLOBAL_VRAM;
use crate::input::KeyInput;
use crate::input::MouseEvent;
use crate::input::GLOBAL_INPUT_MANAGER;
use crate::keyboard::KeyEvent;
use crate::print;
use crate::result::Result;
use crate::x86::is_user_range;
use crate::x86::AppExit;
use core::mem::size_of;
use core::slice;
use core::str;

// An app puts one of these numbers into RDX and runs SYSCALL. The
// arguments are in RSI, RDI, R8, R9 and R10, and the result comes
// back in RAX.
pub const SYSCALL_EXIT: u64 = 0;
pub const SYSCALL_PRINT: u64 = 1;
pub const SYSCALL_DRAW_POINT: u64 = 2;
pub const SYSCALL_NOOP: u64 = 3;
pub const SYSCALL_READ_KEY: u64 = 4;
pub const SYSCALL_GET_MOUSE_EVENT: u64 = 5;
pub const SYSCALL_GET_ARGS_REGION: u64 = 6;

// What a system call returns when it fails. No system call returns
// this on success.
const FAILED: u64 = u64::MAX;

/// The `len` bytes at `ptr` in the memory of the app. An app can pass
/// any number as a pointer, so this refuses a range that the app
/// itself could not use: otherwise the app could make the OS read
/// the memory of the OS on its behalf.
fn user_slice<'a>(ptr: u64, len: u64) -> Result<&'a [u8]> {
    if len == 0 {
        // There is no byte to read, so the pointer may be anything,
        // also null, which a slice must not have.
        return Ok(&[]);
    }
    if !is_user_range(ptr, len) {
        return Err("Not in the memory of the app");
    }
    Ok(unsafe { slice::from_raw_parts(ptr as *const u8, len as usize) })
}

fn sys_exit(args: &[u64; 5]) -> ! {
    exit_current_app(AppExit::Exited(args[0] as i64))
}

/// Prints the string of args[1] bytes at args[0].
fn sys_print(args: &[u64; 5]) -> Result<u64> {
    let s = user_slice(args[0], args[1])?;
    let s = str::from_utf8(s).or(Err("Not a string in UTF-8"))?;
    print!("{s}");
    Ok(0)
}

/// Draws a point of the color args[2] (0xRRGGBB) at the pixel
/// (args[0], args[1]) of the screen. Returns 0, or 1 when the pixel
/// is out of the screen.
fn sys_draw_point(args: &[u64; 5]) -> Result<u64> {
    let (x, y, color) = (args[0] as i64, args[1] as i64, args[2] as u32);
    let mut screen = GLOBAL_VRAM.lock();
    Ok(draw_point(&mut *screen, color, x, y).is_err() as u64)
}

/// Does nothing and returns 0. An app can tell with this whether a
/// system call gets to the OS and back, and how long that takes,
/// without anything else happening.
fn sys_noop(_args: &[u64; 5]) -> Result<u64> {
    Ok(0)
}

/// Returns a character that was typed, or 0 when there is none yet.
/// An app that waits for a key calls this again and again, so the
/// app gives the CPU to the OS here: the tasks of the OS, which read
/// the keyboard, do not run while the app does, and no key would
/// ever arrive.
fn sys_read_key(_args: &[u64; 5]) -> Result<u64> {
    yield_to_os();
    while let Some(k) = GLOBAL_INPUT_MANAGER.pop_key_input() {
        match k {
            KeyInput::Down(KeyEvent::Char(c)) => return Ok(c as u64),
            KeyInput::Down(KeyEvent::Enter) => return Ok('\n' as u64),
            _ => {}
        }
    }
    Ok(0)
}

/// Writes the oldest mouse event that the app has not taken yet,
/// which says where the mouse is and which buttons are down, to the
/// MouseEvent at args[0], and returns 0. When there is no such
/// event, writes nothing and returns 1. Like read_key, this gives
/// the CPU to the OS first, whose tasks read the mouse.
fn sys_get_mouse_event(args: &[u64; 5]) -> Result<u64> {
    if !is_user_range(args[0], size_of::<MouseEvent>() as u64) {
        return Err("Not in the memory of the app");
    }
    yield_to_os();
    let Some(event) = GLOBAL_INPUT_MANAGER.pop_app_mouse_event() else {
        return Ok(1);
    };
    // The app decides the address, so it may not be aligned.
    unsafe { (args[0] as *mut MouseEvent).write_unaligned(event) }
    Ok(0)
}

/// Returns the address of the arguments of the app: the bytes that
/// serialize_args() has made, in memory that the app can read. The
/// app can tell how many bytes there are from the first 8 of them.
fn sys_get_args_region(_args: &[u64; 5]) -> Result<u64> {
    Ok(args_region())
}

pub fn handle_syscall(op: u64, args: &[u64; 5]) -> u64 {
    let result = match op {
        SYSCALL_EXIT => sys_exit(args),
        SYSCALL_PRINT => sys_print(args),
        SYSCALL_DRAW_POINT => sys_draw_point(args),
        SYSCALL_NOOP => sys_noop(args),
        SYSCALL_READ_KEY => sys_read_key(args),
        SYSCALL_GET_MOUSE_EVENT => sys_get_mouse_event(args),
        SYSCALL_GET_ARGS_REGION => sys_get_args_region(args),
        _ => Err("No such system call"),
    };
    result.unwrap_or_else(|e| {
        error!("syscall {op}: {e}");
        FAILED
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppPages;
    use crate::input::MouseButtonState;
    use crate::input::PointerPosition;

    #[test_case]
    fn noop_returns_zero_and_unknown_numbers_fail() {
        assert_eq!(handle_syscall(SYSCALL_NOOP, &[0; 5]), 0);
        assert_eq!(handle_syscall(SYSCALL_NOOP, &[u64::MAX; 5]), 0);
        assert_eq!(handle_syscall(0xffff, &[0; 5]), FAILED);
    }
    #[test_case]
    fn get_mouse_event_gives_every_press_and_release_in_order() {
        let pages = AppPages::alloc(1).expect("alloc failed");
        let ptr = pages.start() as *mut MouseEvent;
        let args = [pages.start(), 0, 0, 0, 0];
        let read = || unsafe { ptr.read() };
        let push = |x, y, l| {
            let event = MouseEvent {
                button: MouseButtonState::from_lrc(l, false, false),
                position: PointerPosition::from_xy(x, y),
            };
            GLOBAL_INPUT_MANAGER.push_app_mouse_event(event);
            event
        };
        GLOBAL_INPUT_MANAGER.clear_app_mouse_events();
        let moved = push(123, 45, false);
        assert_eq!(sys_get_mouse_event(&args), Ok(0));
        assert_eq!(read(), moved);
        // There is no event left, so nothing is written.
        unsafe { ptr.write(MouseEvent::default()) }
        assert_eq!(sys_get_mouse_event(&args), Ok(1));
        assert_eq!(read(), MouseEvent::default());
        // The mouse moves, and the button goes down and up, before
        // the app looks again. The app still gets where the button
        // went down and where it went up. Of the places that the
        // pointer passed with the same buttons, it gets the last.
        let first_move = push(1, 1, false);
        push(2, 2, false);
        let last_move = push(3, 3, false);
        let pressed = push(3, 3, true);
        push(4, 4, true);
        let dragged = push(5, 5, true);
        let released = push(5, 5, false);
        for expected in [first_move, last_move, pressed, dragged, released] {
            assert_eq!(sys_get_mouse_event(&args), Ok(0));
            assert_eq!(read(), expected);
        }
        assert_eq!(sys_get_mouse_event(&args), Ok(1));
        // An address in the memory of the OS, and one that leaves
        // the pages of the app halfway
        static mut OS_DATA: MouseEvent = MouseEvent {
            button: MouseButtonState::from_lrc(false, false, false),
            position: PointerPosition::from_xy(0, 0),
        };
        let kept = push(6, 6, false);
        let os_data = unsafe { core::ptr::addr_of!(OS_DATA) } as u64;
        assert!(sys_get_mouse_event(&[os_data, 0, 0, 0, 0]).is_err());
        assert!(sys_get_mouse_event(&[pages.end() - 8, 0, 0, 0, 0]).is_err());
        // A call that fails does not take the event away.
        assert_eq!(sys_get_mouse_event(&args), Ok(0));
        assert_eq!(read(), kept);
    }
}
