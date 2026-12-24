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

fn print(s: &str) {
    syscall(1, s.as_ptr() as u64, s.len() as u64, 0);
}

/// Draws a point of `color` (0xRRGGBB) at (x, y) of the screen.
fn draw_point(x: i64, y: i64, color: u32) -> bool {
    syscall(2, x as u64, y as u64, color as u64) == 0
}

/// Returns a character that was typed, or None when there is none
/// yet.
fn read_key() -> Option<char> {
    char::from_u32(syscall(4, 0, 0, 0) as u32).filter(|c| *c != '\0')
}

// The OS writes these three values in this order.
#[repr(C)]
#[derive(Default)]
struct MouseEvent {
    buttons: u64,
    x: i64,
    y: i64,
}
const MOUSE_BUTTON_L: u64 = 1 << 0;

/// Returns the state of the mouse when it has changed since the last
/// call.
fn get_mouse_event() -> Option<MouseEvent> {
    let mut event = MouseEvent::default();
    let result = syscall(5, &mut event as *mut MouseEvent as u64, 0, 0);
    (result == 0).then_some(event)
}

fn draw_line(from: (i64, i64), to: (i64, i64), color: u32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let steps = dx.abs().max(dy.abs()).max(1);
    for i in 0..=steps {
        draw_point(from.0 + dx * i / steps, from.1 + dy * i / steps, color);
    }
}

#[no_mangle]
pub extern "C" fn entry() -> ! {
    print("Drag the mouse to draw. q ends this app.\n");
    // Where the stroke has come to, while the left button is down.
    let mut stroke_at: Option<(i64, i64)> = None;
    loop {
        if read_key() == Some('q') {
            exit(0)
        }
        let Some(e) = get_mouse_event() else {
            continue;
        };
        if e.buttons & MOUSE_BUTTON_L == 0 {
            stroke_at = None;
            continue;
        }
        let to = (e.x, e.y);
        draw_line(stroke_at.unwrap_or(to), to, 0xffff00);
        stroke_at = Some(to);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(1)
}
