#![no_std]
#![no_main]

// Where the frame buffer of WasabiOS is on QEMU, and its size. Nobody
// tells an app these: this one just knows them.
const VRAM: *mut u32 = 0xc000_0000 as *mut u32;
const WIDTH: usize = 1280;
const HEIGHT: usize = 800;

const MESSAGE: &[u8] = b"YOU ARE HACKED!";
// Each letter is 5 dots wide and 7 dots high. A row is the lowest 5
// bits of a byte, the left end first.
fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        b'C' => [0x0e, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0e],
        b'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
        b'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        b'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        b'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        b'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        b'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        b'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        b'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        b'!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        _ => [0; 7],
    }
}

fn fill_rect(color: u32, x: usize, y: usize, w: usize, h: usize) {
    for y in y..y + h {
        for x in x..x + w {
            // Nothing stops this write unless the CPU is told to.
            unsafe { VRAM.add(y * WIDTH + x).write_volatile(color) }
        }
    }
}

#[no_mangle]
pub extern "C" fn entry() -> i64 {
    fill_rect(0xff0000, 0, 0, WIDTH, HEIGHT);
    const DOT: usize = 12;
    for (i, c) in MESSAGE.iter().enumerate() {
        for (row, bits) in glyph(*c).iter().enumerate() {
            for col in 0..5 {
                if bits & (0x10 >> col) != 0 {
                    let x = 100 + (i * 6 + col) * DOT;
                    let y = 350 + row * DOT;
                    fill_rect(0xffffff, x, y, DOT, DOT);
                }
            }
        }
    }
    0
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
