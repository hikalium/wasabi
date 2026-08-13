use crate::graphics::BitmapTextWriter;
use crate::gui::Screen;
use crate::gui::GLOBAL_VRAM;
use crate::lpss_uart::lpss_uart;
use crate::mutex::Mutex;
use crate::serial::SerialPort;
use crate::tcp::TCP_SOCKETS;
use crate::uefi::VramBufferInfo;
use core::fmt;
use core::mem::size_of;
use core::slice;

// The console has this many lines at the bottom of the screen. The
// rest of the screen is for what the apps draw: a window of an app
// stays as it is while lines are printed.
const CONSOLE_LINES: i64 = 12;
static GLOBAL_PRINTER: Mutex<BitmapTextWriter<Screen<VramBufferInfo>>> =
    Mutex::new(BitmapTextWriter::new_at_bottom(&GLOBAL_VRAM, CONSOLE_LINES));

// Mirrors `print!`/`println!` output into every TCP socket's tx queue.
// `push_tx_bytes` is a no-op on sockets without an Established
// connection, so this is safe to call unconditionally.
struct TcpMirror;
impl fmt::Write for TcpMirror {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for sock in TCP_SOCKETS.iter() {
            sock.push_tx_bytes(s.as_bytes());
        }
        Ok(())
    }
}

pub fn global_print(args: fmt::Arguments) {
    let mut writer = SerialPort::default();
    fmt::write(&mut writer, args).unwrap();
    let _ = fmt::write(&mut *GLOBAL_PRINTER.lock(), args);
    let _ = fmt::write(&mut TcpMirror, args);
    // Copied out rather than written under its lock: this is reached
    // from everywhere, including the task reading that same port.
    if let Some(mut uart) = lpss_uart() {
        let _ = fmt::write(&mut uart, args);
    }
}

/// Where on the screen the next printed char will go, in pixels.
pub fn cursor_position() -> (i64, i64) {
    GLOBAL_PRINTER.lock().cursor()
}

/// The y of the first line of the console on the screen, in pixels.
pub fn console_top() -> i64 {
    GLOBAL_PRINTER.lock().top()
}

/// Print path used from the `#[panic_handler]`. Always reaches the
/// serial port (no Mutex), and uses `try_lock` for the lockable sinks
/// — if a sink's lock is held by the very chain that's now panicking,
/// we skip that sink instead of spinning into a recursive panic that
/// would triple-fault the box.
pub fn panic_print(args: fmt::Arguments) {
    let mut writer = SerialPort::default();
    let _ = fmt::write(&mut writer, args);
    match GLOBAL_PRINTER.try_lock() {
        Ok(mut printer) => {
            let _ = fmt::write(&mut *printer, args);
        }
        Err(_) => {
            let _ = fmt::write(
                &mut writer,
                format_args!(
                    "[panic_print] GLOBAL_PRINTER is already locked — \
                     panic likely originated inside the print path; \
                     screen output skipped\n"
                ),
            );
        }
    }
    // Skip the TCP mirror entirely: `push_tx_bytes` itself uses a
    // blocking lock and would defeat the point of panic_print. Serial
    // is the authoritative place to look for a panic message anyway.
}

#[macro_export]
macro_rules! print {
        ($($arg:tt)*) => ($crate::print::global_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! println {
        () => ($crate::print!("\n"));
            ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}

#[macro_export]
macro_rules! info {
            ($($arg:tt)*) => ($crate::print!("[INFO]  {}:{:<3}: {}\n",
                    file!(), line!(), format_args!($($arg)*)));
}

#[macro_export]
macro_rules! warn {
            ($($arg:tt)*) => ($crate::print!("[WARN]  {}:{:<3}: {}\n",
                    file!(), line!(), format_args!($($arg)*)));
}

#[macro_export]
macro_rules! error {
            ($($arg:tt)*) => ($crate::print!("[ERROR] {}:{:<3}: {}\n",
                    file!(), line!(), format_args!($($arg)*)));
}

pub fn hexdump_bytes(bytes: &[u8]) {
    let mut i = 0;
    let mut ascii = [0u8; 16];
    let mut offset = 0;
    for v in bytes.iter() {
        if i == 0 {
            print!("{offset:08X}: ");
        }
        print!("{:02X} ", v);
        ascii[i] = *v;
        i += 1;
        if i == 16 {
            print!("|");
            for c in ascii.iter() {
                print!(
                    "{}",
                    match c {
                        0x20..=0x7e => {
                            *c as char
                        }
                        _ => {
                            '.'
                        }
                    }
                );
            }
            println!("|");
            offset += 16;
            i = 0;
        }
    }
    if i != 0 {
        let old_i = i;
        while i < 16 {
            print!("   ");
            i += 1;
        }
        print!("|");
        for c in ascii[0..old_i].iter() {
            print!(
                "{}",
                if (0x20u8..=0x7fu8).contains(c) {
                    *c as char
                } else {
                    '.'
                }
            );
        }
        println!("|");
    }
}
pub fn hexdump_struct<T: Sized>(data: &T) {
    info!("hexdump_struct: {:?}", core::any::type_name::<T>());
    hexdump_bytes(unsafe {
        slice::from_raw_parts(data as *const T as *const u8, size_of::<T>())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn panic_print_returns_while_the_screen_is_locked() {
        // A panic in the middle of printing leaves this lock held.
        // lock() would spin on it and panic again, so panic_print() has
        // to return without it.
        let _held = GLOBAL_PRINTER.lock();
        panic_print(format_args!("panic_print: a line from the test\n"));
    }
}
