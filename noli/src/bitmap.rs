//! A picture that an app keeps in its own memory, and the functions
//! that draw on it.
extern crate alloc;

use crate::error::Error;
use crate::error::Result;
use crate::font::glyph_of;
use crate::font::FONT_HEIGHT;
use crate::font::FONT_WIDTH;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::max;
use core::cmp::min;

/// A picture of `width` x `height` pixels. A pixel is a color in
/// 0xRRGGBB, as Api::draw_point takes it.
#[derive(PartialEq, Eq, Debug)]
pub struct BitmapBuffer {
    pixels: Vec<u32>,
    width: i64,
    height: i64,
}
impl BitmapBuffer {
    /// Every pixel is black at first.
    pub fn new(width: i64, height: i64) -> Self {
        assert!(width >= 0);
        assert!(height >= 0);
        Self {
            pixels: vec![0; (width * height) as usize],
            width,
            height,
        }
    }
    pub fn width(&self) -> i64 {
        self.width
    }
    pub fn height(&self) -> i64 {
        self.height
    }
    /// Returns where the pixel at (x, y) is in `pixels`, which has
    /// the rows of the picture one after another from the top.
    fn index_of(&self, x: i64, y: i64) -> Option<usize> {
        if (0..self.width).contains(&x) && (0..self.height).contains(&y) {
            Some((y * self.width + x) as usize)
        } else {
            None
        }
    }
    /// Returns the color at (x, y), or None when (x, y) is out of
    /// the picture.
    pub fn pixel_at(&self, x: i64, y: i64) -> Option<u32> {
        self.index_of(x, y).map(|i| self.pixels[i])
    }
    pub fn pixel_at_mut(&mut self, x: i64, y: i64) -> Option<&mut u32> {
        self.index_of(x, y).map(|i| &mut self.pixels[i])
    }
}

pub fn bitmap_draw_point(
    buf: &mut BitmapBuffer,
    color: u32,
    x: i64,
    y: i64,
) -> Result<()> {
    *buf.pixel_at_mut(x, y).ok_or(Error::GraphicsOutOfRange)? = color;
    Ok(())
}

/// Returns an error unless every pixel of the `w` x `h` area whose
/// top left corner is at (px, py) is in the picture.
fn check_area(
    buf: &BitmapBuffer,
    px: i64,
    py: i64,
    w: i64,
    h: i64,
) -> Result<()> {
    if px < 0
        || py < 0
        || w < 0
        || h < 0
        || px + w > buf.width()
        || py + h > buf.height()
    {
        Err(Error::GraphicsOutOfRange)
    } else {
        Ok(())
    }
}

/// Fills the `w` x `h` area whose top left corner is at (px, py).
pub fn bitmap_draw_rect(
    buf: &mut BitmapBuffer,
    color: u32,
    px: i64,
    py: i64,
    w: i64,
    h: i64,
) -> Result<()> {
    check_area(buf, px, py, w, h)?;
    for y in py..py + h {
        for x in px..px + w {
            bitmap_draw_point(buf, color, x, y)?;
        }
    }
    Ok(())
}

/// Draws a line from (x0, y0) to (x1, y1), both ends included.
pub fn bitmap_draw_line(
    buf: &mut BitmapBuffer,
    color: u32,
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
) -> Result<()> {
    // The slope is kept as an integer: how many 1 / SLOPE_UNIT
    // pixels y moves while x moves by one pixel.
    const SLOPE_UNIT: i64 = 1 << 20;
    check_area(buf, x0, y0, 1, 1)?;
    check_area(buf, x1, y1, 1, 1)?;
    if x1 < x0 {
        return bitmap_draw_line(buf, color, x1, y1, x0, y0);
    }
    // A steep line has many pixels at the same x. So each x gets the
    // pixels from the y where the line comes in to the y where it
    // goes out.
    let columns = x1 - x0 + 1;
    let slope = (y1 - y0) * SLOPE_UNIT / columns;
    for i in 0..columns {
        let y_in = y0 + slope * i / SLOPE_UNIT;
        let y_out = y0 + slope * (i + 1) / SLOPE_UNIT;
        for y in min(y_in, y_out)..=max(y_in, y_out) {
            bitmap_draw_point(buf, color, x0 + i, y)?;
        }
    }
    // The divisions round toward 0, so the last column may stop one
    // pixel short of the end.
    bitmap_draw_point(buf, color, x1, y1)
}

/// Draws `c` with its top left corner at (px, py). A pixel of the
/// font becomes a square of `scale` x `scale` pixels.
pub fn bitmap_draw_char(
    buf: &mut BitmapBuffer,
    color: u32,
    px: i64,
    py: i64,
    c: char,
    scale: i64,
) -> Result<()> {
    check_area(buf, px, py, FONT_WIDTH * scale, FONT_HEIGHT * scale)?;
    for (y, row) in glyph_of(c).iter().enumerate() {
        for x in 0..FONT_WIDTH {
            if row >> x & 1 == 1 {
                let px = px + x * scale;
                let py = py + y as i64 * scale;
                bitmap_draw_rect(buf, color, px, py, scale, scale)?;
            }
        }
    }
    Ok(())
}

/// Draws `s` on one line from (px, py) to the right.
pub fn bitmap_draw_string(
    buf: &mut BitmapBuffer,
    color: u32,
    px: i64,
    py: i64,
    s: &str,
    scale: i64,
) -> Result<()> {
    for (i, c) in s.chars().enumerate() {
        let px = px + i as i64 * FONT_WIDTH * scale;
        bitmap_draw_char(buf, color, px, py, c, scale)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the picture as lines of text: `#` is a pixel of
    /// `color`, and `.` is any other pixel.
    fn to_text(buf: &BitmapBuffer, color: u32) -> Vec<alloc::string::String> {
        (0..buf.height())
            .map(|y| {
                (0..buf.width())
                    .map(|x| match buf.pixel_at(x, y) {
                        Some(c) if c == color => '#',
                        _ => '.',
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn new_bitmap_is_black() {
        let buf = BitmapBuffer::new(3, 2);
        assert_eq!((buf.width(), buf.height()), (3, 2));
        assert_eq!(to_text(&buf, 0), ["###", "###"]);
    }
    #[test]
    fn pixel_out_of_the_bitmap_is_none() {
        let mut buf = BitmapBuffer::new(3, 2);
        for (x, y) in [(-1, 0), (0, -1), (3, 0), (0, 2), (3, 1), (2, 2)] {
            assert_eq!(buf.pixel_at(x, y), None, "({x}, {y})");
            assert_eq!(buf.pixel_at_mut(x, y), None, "({x}, {y})");
        }
        assert_eq!(buf.pixel_at(2, 1), Some(0));
    }
    #[test]
    fn draw_point_sets_one_pixel() {
        let mut buf = BitmapBuffer::new(3, 2);
        assert_eq!(bitmap_draw_point(&mut buf, 0xff0000, 2, 0), Ok(()));
        assert_eq!(bitmap_draw_point(&mut buf, 0xff0000, 0, 1), Ok(()));
        assert_eq!(to_text(&buf, 0xff0000), ["..#", "#.."]);
    }
    #[test]
    fn draw_point_fails_out_of_the_bitmap() {
        let mut buf = BitmapBuffer::new(3, 2);
        for (x, y) in [(-1, 0), (0, -1), (3, 0), (0, 2)] {
            assert_eq!(
                bitmap_draw_point(&mut buf, 1, x, y),
                Err(Error::GraphicsOutOfRange),
                "({x}, {y})"
            );
        }
        assert_eq!(to_text(&buf, 0), ["###", "###"]);
    }
    #[test]
    fn draw_rect_fills_the_area() {
        let mut buf = BitmapBuffer::new(5, 4);
        assert_eq!(bitmap_draw_rect(&mut buf, 7, 1, 1, 3, 2), Ok(()));
        assert_eq!(to_text(&buf, 7), [".....", ".###.", ".###.", "....."]);
        assert_eq!(bitmap_draw_rect(&mut buf, 7, 0, 0, 5, 4), Ok(()));
        assert_eq!(to_text(&buf, 7), ["#####", "#####", "#####", "#####"]);
    }
    #[test]
    fn draw_rect_of_no_area_draws_nothing() {
        let mut buf = BitmapBuffer::new(5, 4);
        assert_eq!(bitmap_draw_rect(&mut buf, 7, 1, 1, 0, 2), Ok(()));
        assert_eq!(bitmap_draw_rect(&mut buf, 7, 1, 1, 3, 0), Ok(()));
        assert_eq!(to_text(&buf, 0), ["#####", "#####", "#####", "#####"]);
    }
    #[test]
    fn draw_rect_fails_when_a_part_is_out_of_the_bitmap() {
        let mut buf = BitmapBuffer::new(5, 4);
        for (px, py, w, h) in [
            (-1, 0, 2, 2),
            (0, -1, 2, 2),
            (4, 0, 2, 2),
            (0, 3, 2, 2),
            (1, 1, -1, 2),
            (1, 1, 2, -1),
        ] {
            assert_eq!(
                bitmap_draw_rect(&mut buf, 7, px, py, w, h),
                Err(Error::GraphicsOutOfRange),
                "({px}, {py}, {w}, {h})"
            );
        }
        assert_eq!(to_text(&buf, 0), ["#####", "#####", "#####", "#####"]);
    }
    #[test]
    fn draw_line_along_an_axis() {
        let mut buf = BitmapBuffer::new(5, 4);
        assert_eq!(bitmap_draw_line(&mut buf, 7, 1, 0, 3, 0), Ok(()));
        assert_eq!(bitmap_draw_line(&mut buf, 7, 4, 3, 4, 1), Ok(()));
        assert_eq!(bitmap_draw_line(&mut buf, 7, 0, 2, 0, 2), Ok(()));
        assert_eq!(to_text(&buf, 7), [".###.", "....#", "#...#", "....#"]);
    }
    #[test]
    fn draw_line_leaves_no_gap() {
        // Gentle, steep and diagonal lines, down and up.
        let cases = [
            (
                (0, 0, 5, 2),
                ["####..", "...###", ".....#", "......", "......"],
            ),
            (
                (0, 0, 1, 4),
                ["#.....", "#.....", "##....", ".#....", ".#...."],
            ),
            (
                (0, 4, 4, 0),
                ["....#.", "...##.", "..##..", ".##...", "##...."],
            ),
            (
                (1, 0, 3, 4),
                [".#....", ".##...", "..##..", "...#..", "...#.."],
            ),
        ];
        for ((x0, y0, x1, y1), expected) in cases {
            let mut buf = BitmapBuffer::new(6, 5);
            assert_eq!(bitmap_draw_line(&mut buf, 7, x0, y0, x1, y1), Ok(()));
            assert_eq!(to_text(&buf, 7), expected, "({x0}, {y0})-({x1}, {y1})");
            // The same pixels from the other end.
            let mut buf = BitmapBuffer::new(6, 5);
            assert_eq!(bitmap_draw_line(&mut buf, 7, x1, y1, x0, y0), Ok(()));
            assert_eq!(to_text(&buf, 7), expected, "({x1}, {y1})-({x0}, {y0})");
        }
    }
    #[test]
    fn draw_line_fails_when_an_end_is_out_of_the_bitmap() {
        let mut buf = BitmapBuffer::new(5, 4);
        for (x0, y0, x1, y1) in
            [(-1, 0, 2, 2), (0, 0, 5, 2), (0, 0, 2, 4), (2, -1, 2, 2)]
        {
            assert_eq!(
                bitmap_draw_line(&mut buf, 7, x0, y0, x1, y1),
                Err(Error::GraphicsOutOfRange),
                "({x0}, {y0})-({x1}, {y1})"
            );
        }
        assert_eq!(to_text(&buf, 0), ["#####", "#####", "#####", "#####"]);
    }

    /// Returns the pixels of `c` as a picture of the size of the font.
    fn glyph_picture(c: char) -> BitmapBuffer {
        let mut buf = BitmapBuffer::new(FONT_WIDTH, FONT_HEIGHT);
        bitmap_draw_char(&mut buf, 7, 0, 0, c, 1).unwrap();
        buf
    }
    #[test]
    fn draw_char_draws_the_glyph() {
        // 0x21 in font.txt.
        const EXCLAMATION: [&str; 16] = [
            "........", "...#....", "...#....", "...#....", "...#....",
            "...#....", "...#....", "...#....", "...#....", "...#....",
            "........", "........", "...#....", "...#....", "........",
            "........",
        ];
        assert_eq!(to_text(&glyph_picture('!'), 7), EXCLAMATION);
    }
    #[test]
    fn draw_char_keeps_the_pixels_that_the_glyph_does_not_have() {
        let mut buf = BitmapBuffer::new(10, 18);
        bitmap_draw_rect(&mut buf, 3, 0, 0, 10, 18).unwrap();
        assert_eq!(bitmap_draw_char(&mut buf, 7, 1, 1, '!', 1), Ok(()));
        let glyph = glyph_picture('!');
        for y in 0..18 {
            for x in 0..10 {
                let expected = match glyph.pixel_at(x - 1, y - 1) {
                    Some(7) => 7,
                    _ => 3,
                };
                assert_eq!(buf.pixel_at(x, y), Some(expected), "({x}, {y})");
            }
        }
    }
    #[test]
    fn draw_char_makes_a_pixel_of_the_font_a_square_of_the_scale() {
        let glyph = glyph_picture('A');
        for scale in 1..=3 {
            let mut buf = BitmapBuffer::new(
                FONT_WIDTH * scale + 2,
                FONT_HEIGHT * scale + 1,
            );
            assert_eq!(bitmap_draw_char(&mut buf, 7, 2, 1, 'A', scale), Ok(()));
            for y in 0..buf.height() {
                for x in 0..buf.width() {
                    let expected = match (x >= 2, y >= 1) {
                        (true, true) => glyph
                            .pixel_at((x - 2) / scale, (y - 1) / scale)
                            .unwrap(),
                        _ => 0,
                    };
                    assert_eq!(
                        buf.pixel_at(x, y),
                        Some(expected),
                        "({x}, {y})"
                    );
                }
            }
        }
    }
    #[test]
    fn draw_char_fails_when_a_part_is_out_of_the_bitmap() {
        for scale in 1..=3 {
            let (w, h) = (FONT_WIDTH * scale, FONT_HEIGHT * scale);
            let mut buf = BitmapBuffer::new(w + 1, h + 1);
            for (px, py) in [(-1, 0), (0, -1), (2, 0), (0, 2)] {
                assert_eq!(
                    bitmap_draw_char(&mut buf, 7, px, py, 'A', scale),
                    Err(Error::GraphicsOutOfRange),
                    "({px}, {py}) x{scale}"
                );
            }
            assert_eq!(buf, BitmapBuffer::new(w + 1, h + 1));
            assert_eq!(bitmap_draw_char(&mut buf, 7, 1, 1, 'A', scale), Ok(()));
        }
    }
    #[test]
    fn draw_string_puts_the_characters_side_by_side() {
        for scale in 1..=3 {
            let (w, h) = (FONT_WIDTH * scale, FONT_HEIGHT * scale);
            let mut buf = BitmapBuffer::new(1 + w * 3, 2 + h);
            let mut expected = BitmapBuffer::new(1 + w * 3, 2 + h);
            assert_eq!(
                bitmap_draw_string(&mut buf, 7, 1, 2, "A!b", scale),
                Ok(())
            );
            bitmap_draw_char(&mut expected, 7, 1, 2, 'A', scale).unwrap();
            bitmap_draw_char(&mut expected, 7, 1 + w, 2, '!', scale).unwrap();
            bitmap_draw_char(&mut expected, 7, 1 + w * 2, 2, 'b', scale)
                .unwrap();
            assert_eq!(buf, expected);
        }
    }
    #[test]
    fn draw_string_stops_at_the_character_that_does_not_fit() {
        let mut buf = BitmapBuffer::new(FONT_WIDTH * 2 + 7, FONT_HEIGHT);
        let mut expected = BitmapBuffer::new(FONT_WIDTH * 2 + 7, FONT_HEIGHT);
        assert_eq!(
            bitmap_draw_string(&mut buf, 7, 0, 0, "abc", 1),
            Err(Error::GraphicsOutOfRange)
        );
        bitmap_draw_string(&mut expected, 7, 0, 0, "ab", 1).unwrap();
        assert_eq!(buf, expected);
    }
}
