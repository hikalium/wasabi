use crate::app::exit_current_app;
use crate::app::yield_to_os;
use crate::error;
use crate::graphics::draw_point;
use crate::gui::GLOBAL_VRAM;
use crate::input::KeyInput;
use crate::input::GLOBAL_INPUT_MANAGER;
use crate::keyboard::KeyEvent;
use crate::print;
use crate::result::Result;
use crate::x86::is_user_range;
use crate::x86::AppExit;
use core::slice;
use core::str;

// An app puts one of these numbers into RDX and runs SYSCALL. The
// arguments are in RSI, RDI, R8, R9 and R10, and the result comes
// back in RAX.
pub const SYSCALL_EXIT: u64 = 0;
pub const SYSCALL_PRINT: u64 = 1;
pub const SYSCALL_DRAW_POINT: u64 = 2;
pub const SYSCALL_READ_KEY: u64 = 4;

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

pub fn handle_syscall(op: u64, args: &[u64; 5]) -> u64 {
    let result = match op {
        SYSCALL_EXIT => sys_exit(args),
        SYSCALL_PRINT => sys_print(args),
        SYSCALL_DRAW_POINT => sys_draw_point(args),
        SYSCALL_READ_KEY => sys_read_key(args),
        _ => Err("No such system call"),
    };
    result.unwrap_or_else(|e| {
        error!("syscall {op}: {e}");
        FAILED
    })
}
