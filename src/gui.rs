use crate::graphics::Bitmap;
use crate::mutex::Mutex;
use crate::uefi::VramBufferInfo;

// The arrow that shows where the mouse is. Its tip, the top left corner,
// is the position of the mouse. '#' is a black pixel, '.' is a white one,
// and a space leaves the pixel of the screen as it is.
const MOUSE_CURSOR: [&str; 18] = [
    "#           ",
    "##          ",
    "#.#         ",
    "#..#        ",
    "#...#       ",
    "#....#      ",
    "#.....#     ",
    "#......#    ",
    "#.......#   ",
    "#........#  ",
    "#.........# ",
    "#......#####",
    "#...#..#    ",
    "#..# #..#   ",
    "#.#  #..#   ",
    "##    #..#  ",
    "#     #..#  ",
    "       ##   ",
];
const MOUSE_CURSOR_WIDTH: usize = 12;
const MOUSE_CURSOR_HEIGHT: usize = MOUSE_CURSOR.len();

// The pixels of the cursor that are drawn, as offsets from its tip.
fn mouse_cursor_pixels() -> impl Iterator<Item = (i64, i64, u32)> {
    MOUSE_CURSOR.iter().enumerate().flat_map(|(dy, row)| {
        row.bytes().enumerate().filter_map(move |(dx, c)| match c {
            b'#' => Some((dx as i64, dy as i64, 0x000000)),
            b'.' => Some((dx as i64, dy as i64, 0xffffff)),
            _ => None,
        })
    })
}

/// A bitmap with a mouse cursor on top of it.
///
/// The cursor is drawn into the same pixels as everything else, so the
/// pixels that it covers are kept in `under_cursor` and put back when
/// the cursor is taken away. Every drawing function reaches the pixels
/// through [`Bitmap::buf_mut`], and that takes the cursor away first.
/// So nothing is ever drawn over the cursor, and the pixels kept in
/// `under_cursor` are always the ones to put back. The cursor stays
/// away until [`Screen::show_cursor`] is called again.
pub struct Screen<T: Bitmap> {
    bitmap: T,
    cursor_at: Option<(i64, i64)>,
    under_cursor: [u32; MOUSE_CURSOR_WIDTH * MOUSE_CURSOR_HEIGHT],
}
impl<T: Bitmap> Screen<T> {
    pub const fn new(bitmap: T) -> Self {
        Self {
            bitmap,
            cursor_at: None,
            under_cursor: [0; MOUSE_CURSOR_WIDTH * MOUSE_CURSOR_HEIGHT],
        }
    }
    /// Where the cursor is drawn now, if it is.
    pub fn cursor_at(&self) -> Option<(i64, i64)> {
        self.cursor_at
    }
    /// Draws the cursor with its tip at (x, y), after taking it away
    /// from where it was.
    pub fn show_cursor(&mut self, x: i64, y: i64) {
        self.hide_cursor();
        for (i, (dx, dy, color)) in mouse_cursor_pixels().enumerate() {
            if let Some(pixel) = self.bitmap.pixel_at_mut(x + dx, y + dy) {
                self.under_cursor[i] = *pixel;
                *pixel = color;
            }
        }
        self.cursor_at = Some((x, y));
    }
    /// Takes the cursor away by putting back the pixels under it.
    pub fn hide_cursor(&mut self) {
        let Some((x, y)) = self.cursor_at.take() else {
            return;
        };
        for (i, (dx, dy, _)) in mouse_cursor_pixels().enumerate() {
            if let Some(pixel) = self.bitmap.pixel_at_mut(x + dx, y + dy) {
                *pixel = self.under_cursor[i];
            }
        }
    }
}
impl<T: Bitmap> Bitmap for Screen<T> {
    fn bytes_per_pixel(&self) -> i64 {
        self.bitmap.bytes_per_pixel()
    }
    fn pixels_per_line(&self) -> i64 {
        self.bitmap.pixels_per_line()
    }
    fn width(&self) -> i64 {
        self.bitmap.width()
    }
    fn height(&self) -> i64 {
        self.bitmap.height()
    }
    fn buf_mut(&mut self) -> *mut u8 {
        self.hide_cursor();
        self.bitmap.buf_mut()
    }
}

pub static GLOBAL_VRAM: Mutex<Screen<VramBufferInfo>> =
    Mutex::new(Screen::new(VramBufferInfo::null()));

pub fn set_global_vram(vram: VramBufferInfo) {
    *GLOBAL_VRAM.lock() = Screen::new(vram);
}
pub fn global_vram_resolutions() -> (i64, i64) {
    let vram = GLOBAL_VRAM.lock();
    (vram.width(), vram.height())
}

#[cfg(test)]
mod tests {
    use super::Screen;
    use crate::bitmap::BitmapBuffer;
    use crate::graphics::fill_rect;
    use crate::graphics::Bitmap;

    // Something for the cursor to cover: a bitmap in which every pixel
    // has a color of its own.
    fn new_bitmap() -> BitmapBuffer {
        let mut bitmap = BitmapBuffer::new(64, 64, 64);
        for y in 0..64 {
            for x in 0..64 {
                *bitmap.pixel_at_mut(x, y).unwrap() = (y * 64 + x) as u32;
            }
        }
        bitmap
    }

    #[test_case]
    fn hide_cursor_puts_back_what_was_under_the_cursor() {
        // (60, 60) leaves most of the cursor off the bitmap.
        for (x, y) in [(10, 10), (60, 60), (-5, -5)] {
            let mut screen = Screen::new(new_bitmap());
            screen.show_cursor(x, y);
            assert_eq!(screen.cursor_at(), Some((x, y)));
            screen.hide_cursor();
            assert_eq!(screen.cursor_at(), None);
            assert_eq!(screen.bitmap, new_bitmap());
        }
    }

    #[test_case]
    fn show_cursor_changes_the_pixels_under_the_cursor() {
        let mut screen = Screen::new(new_bitmap());
        screen.show_cursor(10, 10);
        assert_ne!(screen.bitmap, new_bitmap());
    }

    #[test_case]
    fn show_cursor_moves_the_cursor() {
        let mut moved = Screen::new(new_bitmap());
        moved.show_cursor(10, 10);
        moved.show_cursor(30, 20);
        let mut placed = Screen::new(new_bitmap());
        placed.show_cursor(30, 20);
        assert_eq!(moved.bitmap, placed.bitmap);
    }

    #[test_case]
    fn drawing_takes_the_cursor_away_first() {
        let mut screen = Screen::new(new_bitmap());
        screen.show_cursor(10, 10);
        // Draw across the cursor, and next to it.
        fill_rect(&mut screen, 0xff0000, 8, 8, 8, 8).unwrap();
        assert_eq!(screen.cursor_at(), None);
        let mut expected = new_bitmap();
        fill_rect(&mut expected, 0xff0000, 8, 8, 8, 8).unwrap();
        assert_eq!(screen.bitmap, expected);
    }
}
