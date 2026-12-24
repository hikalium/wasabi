//! A window with a title bar.
extern crate alloc;

use crate::bitmap::bitmap_draw_line;
use crate::bitmap::bitmap_draw_rect;
use crate::bitmap::bitmap_draw_string;
use crate::error::Error;
use crate::error::Result;
use crate::font::FONT_HEIGHT;
use crate::font::FONT_WIDTH;
use crate::rect::Rect;
use crate::sheet::Sheet;
use alloc::string::String;

const WHITE: u32 = 0xffffff;
const DARKBLUE: u32 = 0x00008b;
const GREY: u32 = 0x808080;
const DARKGREY: u32 = 0x5a5a5a;
const BLACK: u32 = 0x000000;

pub const TITLE_BAR_HEIGHT: i64 = 24;

/// How large the characters of a string are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringSize {
    /// The size of the font: 8x16 pixels.
    Medium,
    /// Two times the size of the font.
    Large,
    /// Three times the size of the font.
    XLarge,
}

/// A window of an app: a sheet with a title bar at its top. What an
/// app draws on it comes out on the screen at the next flush.
#[derive(Debug)]
pub struct Window {
    name: String,
    sheet: Sheet,
}
impl Window {
    /// Makes a window of `width` x `height` pixels, the title bar
    /// included, at (x, y) of the screen. `color` fills the area
    /// under the title bar.
    pub fn new(
        name: String,
        color: u32,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
    ) -> Result<Self> {
        let rect =
            Rect::new(x, y, width, height).ok_or(Error::GraphicsOutOfRange)?;
        let mut sheet = Sheet::new(rect);
        bitmap_draw_rect(sheet.bitmap(), color, 0, 0, width, height)?;
        let mut window = Self { name, sheet };
        window.draw_title_bar()?;
        Ok(window)
    }
    fn draw_title_bar(&mut self) -> Result<()> {
        const BUTTON_SIZE: i64 = 16;
        let bitmap = self.sheet.bitmap();
        let width = bitmap.width();
        bitmap_draw_rect(bitmap, DARKBLUE, 0, 0, width, TITLE_BAR_HEIGHT)?;
        bitmap_draw_string(bitmap, WHITE, 5, 3, &self.name, 1)?;

        // The close button. The light comes from the top left: its
        // top and left edges are bright, and the others are dark.
        let (left, top) = (width - 6 - BUTTON_SIZE, 4);
        let (right, bottom) = (left + BUTTON_SIZE, top + BUTTON_SIZE);
        bitmap_draw_rect(bitmap, GREY, left, top, BUTTON_SIZE, BUTTON_SIZE)?;
        bitmap_draw_line(bitmap, WHITE, left, top, right, top)?;
        bitmap_draw_line(bitmap, WHITE, left, top, left, bottom)?;
        bitmap_draw_line(bitmap, DARKGREY, left, bottom, right, bottom)?;
        bitmap_draw_line(bitmap, DARKGREY, right, top, right, bottom)?;

        // The x mark on the close button.
        let (x0, x1) = (left + 4, left + 12);
        let (y0, y1) = (top + 4, top + 12);
        bitmap_draw_line(bitmap, BLACK, x0, y0, x1, y1)?;
        bitmap_draw_line(bitmap, BLACK, x0, y1, x1, y0)
    }
    /// Draws the whole window on the screen.
    pub fn flush(&self) {
        self.sheet.flush();
    }
    /// Draws the part of the window that is in `area` of the screen.
    pub fn flush_area(&self, area: Rect) {
        self.sheet.flush_area(area);
    }
    /// Returns where the row `y` of the area under the title bar is
    /// in the sheet.
    fn sheet_y(y: i64) -> Result<i64> {
        if y < 0 {
            Err(Error::GraphicsOutOfRange)
        } else {
            Ok(y + TITLE_BAR_HEIGHT)
        }
    }
    /// Fills the `width` x `height` area at (px, py). As in the other
    /// methods that draw, (0, 0) is the top left corner of the area
    /// under the title bar.
    pub fn fill_rect(
        &mut self,
        color: u32,
        px: i64,
        py: i64,
        width: i64,
        height: i64,
    ) -> Result<()> {
        let py = Self::sheet_y(py)?;
        bitmap_draw_rect(self.sheet.bitmap(), color, px, py, width, height)
    }
    /// Draws a line from (x0, y0) to (x1, y1), both ends included.
    pub fn draw_line(
        &mut self,
        color: u32,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
    ) -> Result<()> {
        let y0 = Self::sheet_y(y0)?;
        let y1 = Self::sheet_y(y1)?;
        bitmap_draw_line(self.sheet.bitmap(), color, x0, y0, x1, y1)
    }
    /// Draws `s` on one line from (x, y) to the right, with a line
    /// under it when `underline` is true.
    pub fn draw_string(
        &mut self,
        color: u32,
        x: i64,
        y: i64,
        s: &str,
        size: StringSize,
        underline: bool,
    ) -> Result<()> {
        let scale = match size {
            StringSize::Medium => 1,
            StringSize::Large => 2,
            StringSize::XLarge => 3,
        };
        let y = Self::sheet_y(y)?;
        let bitmap = self.sheet.bitmap();
        bitmap_draw_string(bitmap, color, x, y, s, scale)?;
        if underline {
            let width = s.chars().count() as i64 * FONT_WIDTH * scale;
            let y = y + FONT_HEIGHT * scale;
            bitmap_draw_line(bitmap, color, x, y, x + width, y)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitmap::BitmapBuffer;
    use alloc::string::ToString;
    use alloc::vec::Vec;

    const GREEN: u32 = 0x00ff00;
    /// A green window of 100x60 pixels at (10, 20) of the screen.
    fn new_window() -> Window {
        Window::new("test".to_string(), GREEN, 10, 20, 100, 60).unwrap()
    }
    fn pixel_at(window: &mut Window, x: i64, y: i64) -> Option<u32> {
        window.sheet.bitmap().pixel_at(x, y)
    }
    /// Checks that the sheet of the window has the pixels of
    /// `expected` from (left, top) of the sheet.
    fn assert_area_eq(
        window: &mut Window,
        left: i64,
        top: i64,
        expected: &BitmapBuffer,
    ) {
        for y in 0..expected.height() {
            for x in 0..expected.width() {
                assert_eq!(
                    pixel_at(window, left + x, top + y),
                    expected.pixel_at(x, y),
                    "({x}, {y})"
                );
            }
        }
    }
    /// A picture of `color` that is as large as the area under the
    /// title bar of new_window().
    fn new_content(color: u32) -> BitmapBuffer {
        let mut content = BitmapBuffer::new(100, 60 - TITLE_BAR_HEIGHT);
        bitmap_draw_rect(&mut content, color, 0, 0, 100, 36).unwrap();
        content
    }

    #[test]
    fn new_window_has_a_title_bar_over_the_color_of_the_app() {
        let mut window = new_window();
        assert_eq!(window.sheet.rect(), Rect::new(10, 20, 100, 60).unwrap());
        assert_eq!(pixel_at(&mut window, 0, 0), Some(DARKBLUE));
        assert_eq!(pixel_at(&mut window, 99, 0), Some(DARKBLUE));
        assert_eq!(pixel_at(&mut window, 0, 23), Some(DARKBLUE));
        assert_eq!(pixel_at(&mut window, 99, 23), Some(DARKBLUE));
        assert_area_eq(&mut window, 0, TITLE_BAR_HEIGHT, &new_content(GREEN));
    }
    #[test]
    fn title_bar_has_the_name_of_the_window() {
        let mut window = new_window();
        // 4 characters of 8x16 pixels.
        let mut expected = BitmapBuffer::new(32, 16);
        bitmap_draw_rect(&mut expected, DARKBLUE, 0, 0, 32, 16).unwrap();
        bitmap_draw_string(&mut expected, WHITE, 0, 0, "test", 1).unwrap();
        assert_area_eq(&mut window, 5, 3, &expected);
    }
    #[test]
    fn title_bar_has_a_close_button() {
        // The 19x19 pixels around the close button.
        const EXPECTED: [&str; 19] = [
            "bbbbbbbbbbbbbbbbbbb",
            "bWWWWWWWWWWWWWWWWDb",
            "bW...............Db",
            "bW...............Db",
            "bW...............Db",
            "bW...XX......X...Db",
            "bW....XX....XX...Db",
            "bW.....XX..XX....Db",
            "bW......XXXX.....Db",
            "bW.......XX......Db",
            "bW......XXXX.....Db",
            "bW.....XX..XX....Db",
            "bW....XX....XX...Db",
            "bW...XX......X...Db",
            "bW...............Db",
            "bW...............Db",
            "bW...............Db",
            "bDDDDDDDDDDDDDDDDDb",
            "bbbbbbbbbbbbbbbbbbb",
        ];
        let mut window = new_window();
        let actual: Vec<alloc::string::String> = (3..22)
            .map(|y| {
                (77..96)
                    .map(|x| match pixel_at(&mut window, x, y) {
                        Some(DARKBLUE) => 'b',
                        Some(WHITE) => 'W',
                        Some(GREY) => '.',
                        Some(DARKGREY) => 'D',
                        Some(BLACK) => 'X',
                        _ => '?',
                    })
                    .collect()
            })
            .collect();
        assert_eq!(actual, EXPECTED);
    }
    #[test]
    fn window_too_small_for_its_title_bar_is_an_error() {
        for (width, height) in [(100, 23), (21, 60), (36, 60), (-1, 60)] {
            let window =
                Window::new("test".to_string(), GREEN, 0, 0, width, height);
            assert_eq!(
                window.err(),
                Some(Error::GraphicsOutOfRange),
                "{width}x{height}"
            );
        }
        assert!(Window::new("test".to_string(), GREEN, 0, 0, 37, 24).is_ok());
    }
    #[test]
    fn fill_rect_draws_under_the_title_bar() {
        let mut window = new_window();
        let mut expected = new_content(GREEN);
        assert_eq!(window.fill_rect(7, 0, 0, 100, 36), Ok(()));
        assert_eq!(window.fill_rect(8, 98, 1, 2, 3), Ok(()));
        assert_eq!(window.fill_rect(9, 4, 5, 0, 0), Ok(()));
        bitmap_draw_rect(&mut expected, 7, 0, 0, 100, 36).unwrap();
        bitmap_draw_rect(&mut expected, 8, 98, 1, 2, 3).unwrap();
        assert_area_eq(&mut window, 0, TITLE_BAR_HEIGHT, &expected);
    }
    #[test]
    fn draw_line_draws_under_the_title_bar() {
        let mut window = new_window();
        let mut expected = new_content(GREEN);
        assert_eq!(window.draw_line(7, 0, 0, 99, 0), Ok(()));
        assert_eq!(window.draw_line(8, 99, 35, 3, 2), Ok(()));
        bitmap_draw_line(&mut expected, 7, 0, 0, 99, 0).unwrap();
        bitmap_draw_line(&mut expected, 8, 99, 35, 3, 2).unwrap();
        assert_area_eq(&mut window, 0, TITLE_BAR_HEIGHT, &expected);
    }
    #[test]
    fn drawing_out_of_the_area_under_the_title_bar_is_an_error() {
        let mut window = new_window();
        let out_of_range = Err(Error::GraphicsOutOfRange);
        assert_eq!(window.fill_rect(7, 0, -1, 10, 10), out_of_range);
        assert_eq!(window.fill_rect(7, -1, 0, 10, 10), out_of_range);
        assert_eq!(window.fill_rect(7, 91, 0, 10, 10), out_of_range);
        assert_eq!(window.fill_rect(7, 0, 27, 10, 10), out_of_range);
        assert_eq!(window.draw_line(7, 0, -1, 10, 10), out_of_range);
        assert_eq!(window.draw_line(7, 0, 10, 10, -1), out_of_range);
        assert_eq!(window.draw_line(7, -1, 0, 10, 10), out_of_range);
        assert_eq!(window.draw_line(7, 0, 0, 100, 10), out_of_range);
        assert_eq!(window.draw_line(7, 0, 0, 10, 36), out_of_range);
        // The title bar and the area under it are as they were.
        assert_eq!(window.sheet, new_window().sheet);
    }
    #[test]
    fn draw_string_draws_in_the_size() {
        let sizes = [
            (StringSize::Medium, 1),
            (StringSize::Large, 2),
            (StringSize::XLarge, 3),
        ];
        for (size, scale) in sizes {
            let mut window =
                Window::new("".to_string(), GREEN, 0, 0, 100, 100).unwrap();
            let mut expected = BitmapBuffer::new(100, 100 - TITLE_BAR_HEIGHT);
            bitmap_draw_rect(&mut expected, GREEN, 0, 0, 100, 76).unwrap();
            assert_eq!(window.draw_string(7, 2, 1, "Hi", size, false), Ok(()));
            bitmap_draw_string(&mut expected, 7, 2, 1, "Hi", scale).unwrap();
            assert_area_eq(&mut window, 0, TITLE_BAR_HEIGHT, &expected);
        }
    }
    #[test]
    fn underline_is_right_under_the_characters() {
        let sizes = [
            (StringSize::Medium, 1),
            (StringSize::Large, 2),
            (StringSize::XLarge, 3),
        ];
        for (size, scale) in sizes {
            let mut window =
                Window::new("".to_string(), GREEN, 0, 0, 100, 100).unwrap();
            let mut expected = BitmapBuffer::new(100, 100 - TITLE_BAR_HEIGHT);
            bitmap_draw_rect(&mut expected, GREEN, 0, 0, 100, 76).unwrap();
            assert_eq!(window.draw_string(7, 2, 1, "Hi", size, true), Ok(()));
            bitmap_draw_string(&mut expected, 7, 2, 1, "Hi", scale).unwrap();
            let y = 1 + FONT_HEIGHT * scale;
            let right = 2 + FONT_WIDTH * 2 * scale;
            bitmap_draw_line(&mut expected, 7, 2, y, right, y).unwrap();
            assert_area_eq(&mut window, 0, TITLE_BAR_HEIGHT, &expected);
        }
    }
    #[test]
    fn draw_string_out_of_the_area_under_the_title_bar_is_an_error() {
        let mut window = new_window();
        let size = StringSize::Medium;
        for (x, y) in [(0, -1), (-1, 0), (93, 0), (0, 21)] {
            assert_eq!(
                window.draw_string(7, x, y, "a", size, false),
                Err(Error::GraphicsOutOfRange),
                "({x}, {y})"
            );
        }
        // The title bar and the area under it are as they were.
        assert_eq!(window.sheet, new_window().sheet);
    }
    #[test]
    fn toolbar_of_the_browser_can_be_drawn() {
        // What saba, the browser of the book on browsers, draws first.
        const WIDTH: i64 = 600;
        const TOOLBAR_HEIGHT: i64 = 26;
        const ADDRESSBAR_HEIGHT: i64 = 20;
        const LIGHTGREY: u32 = 0xd3d3d3;
        let mut window =
            Window::new("saba".to_string(), WHITE, 30, 50, WIDTH, 400).unwrap();
        let w = &mut window;
        let size = StringSize::Medium;
        assert_eq!(w.fill_rect(LIGHTGREY, 0, 0, WIDTH, TOOLBAR_HEIGHT), Ok(()));
        assert_eq!(w.draw_line(GREY, 0, 26, WIDTH - 1, 26), Ok(()));
        assert_eq!(w.draw_line(DARKGREY, 0, 27, WIDTH - 1, 27), Ok(()));
        assert_eq!(w.draw_string(BLACK, 5, 5, "Address:", size, false), Ok(()));
        assert_eq!(
            w.fill_rect(WHITE, 70, 2, WIDTH - 74, 2 + ADDRESSBAR_HEIGHT),
            Ok(())
        );
        assert_eq!(w.draw_line(GREY, 70, 2, WIDTH - 4, 2), Ok(()));
        assert_eq!(w.draw_line(GREY, 70, 2, 70, 2 + ADDRESSBAR_HEIGHT), Ok(()));
        assert_eq!(w.draw_line(BLACK, 71, 3, WIDTH - 5, 3), Ok(()));
        assert_eq!(w.draw_line(GREY, 71, 3, 71, 1 + ADDRESSBAR_HEIGHT), Ok(()));
        assert_eq!(pixel_at(w, 0, TITLE_BAR_HEIGHT), Some(LIGHTGREY));
        assert_eq!(pixel_at(w, 70, TITLE_BAR_HEIGHT + 2), Some(GREY));
        assert_eq!(pixel_at(w, 72, TITLE_BAR_HEIGHT + 4), Some(WHITE));
        assert_eq!(pixel_at(w, 0, TITLE_BAR_HEIGHT + 28), Some(WHITE));
    }
}
