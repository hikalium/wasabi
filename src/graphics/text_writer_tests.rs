extern crate alloc;

use super::*;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

// A bitmap in the heap, so that a test can read what was drawn.
struct TestBitmap {
    pixels: Vec<u32>,
    width: i64,
    height: i64,
}
impl TestBitmap {
    fn new(width: i64, height: i64) -> Self {
        Self {
            pixels: vec![0; (width * height) as usize],
            width,
            height,
        }
    }
}
impl Bitmap for TestBitmap {
    fn bytes_per_pixel(&self) -> i64 {
        4
    }
    fn pixels_per_line(&self) -> i64 {
        self.width
    }
    fn width(&self) -> i64 {
        self.width
    }
    fn height(&self) -> i64 {
        self.height
    }
    fn buf_mut(&mut self) -> *mut u8 {
        self.pixels.as_mut_ptr() as *mut u8
    }
}

// True if something is drawn on the given line of text.
fn line_has_ink<T: Bitmap>(buf: &mut T, line: i64) -> bool {
    let (w, top) = (buf.width(), line * 16);
    (top..top + 16)
        .any(|y| (0..w).any(|x| buf.pixel_at_mut(x, y) != Some(&mut 0)))
}
// Writes `text` on a bitmap that has two lines of two chars. Returns
// where the cursor is after that, and which of the lines have ink.
fn write_on_two_lines(text: &str) -> ((i64, i64), [bool; 2]) {
    let mut w = BitmapTextWriter::new(TestBitmap::new(16, 32));
    write!(w, "{text}").unwrap();
    let has_ink = [0, 1].map(|line| line_has_ink(&mut w.buf, line));
    ((w.cursor_x, w.cursor_y), has_ink)
}

#[test_case]
fn text_wraps_onto_a_cleared_line() {
    assert_eq!(write_on_two_lines("AB"), ((0, 16), [true, false]));
    assert_eq!(write_on_two_lines("ABC"), ((8, 16), [true, true]));
    // After the last line comes the first line again, and what was
    // written there is cleared.
    assert_eq!(write_on_two_lines("ABCD"), ((0, 0), [false, true]));
    // A newline clears the line that it moves to as well.
    assert_eq!(write_on_two_lines("ABCD\n"), ((0, 16), [false, false]));
}

#[test_case]
fn backspace_erases_the_char_before_the_cursor() {
    assert_eq!(write_on_two_lines("A\x08"), ((0, 0), [false, false]));
    // At the left edge there is no char to go back to.
    assert_eq!(write_on_two_lines("\x08"), ((0, 0), [false, false]));
}
