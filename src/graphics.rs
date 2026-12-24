use crate::font::get_glyph_width;
use crate::font::lookup_font_16x16;
use crate::font::lookup_font_8x16;
use crate::mutex::Mutex;
use crate::result::Result;
use core::cmp::max;
use core::cmp::min;
use core::fmt;
use core::ops::Range;

pub trait Bitmap {
    fn bytes_per_pixel(&self) -> i64;
    fn pixels_per_line(&self) -> i64;
    fn width(&self) -> i64;
    fn height(&self) -> i64;
    fn buf_mut(&mut self) -> *mut u8;
    /// # Safety
    ///
    /// Returned pointer is valid as long as the given coordinates are valid
    /// which means that passing is_in_*_range tests.
    unsafe fn unchecked_pixel_at_mut(&mut self, x: i64, y: i64) -> *mut u32 {
        self.buf_mut().add(
            ((y * self.pixels_per_line() + x) * self.bytes_per_pixel())
                as usize,
        ) as *mut u32
    }
    fn pixel_at_mut(&mut self, x: i64, y: i64) -> Option<&mut u32> {
        if self.is_in_x_range(x) && self.is_in_y_range(y) {
            // SAFETY: (x, y) is always validated by the checks above.
            unsafe { Some(&mut *(self.unchecked_pixel_at_mut(x, y))) }
        } else {
            None
        }
    }
    fn is_in_x_range(&self, px: i64) -> bool {
        0 <= px && px < min(self.width(), self.pixels_per_line())
    }
    fn is_in_y_range(&self, py: i64) -> bool {
        0 <= py && py < self.height()
    }
}

/// # Safety
///
/// (x, y) must be a valid point in the buf.
unsafe fn unchecked_draw_point<T: Bitmap>(
    buf: &mut T,
    color: u32,
    x: i64,
    y: i64,
) {
    *buf.unchecked_pixel_at_mut(x, y) = color;
}
pub fn draw_point<T: Bitmap>(
    buf: &mut T,
    color: u32,
    x: i64,
    y: i64,
) -> Result<()> {
    *(buf.pixel_at_mut(x, y).ok_or("Out of Range")?) = color;
    Ok(())
}

pub fn fill_rect<T: Bitmap>(
    buf: &mut T,
    color: u32,
    px: i64,
    py: i64,
    w: i64,
    h: i64,
) -> Result<()> {
    if !buf.is_in_x_range(px)
        || !buf.is_in_y_range(py)
        || !buf.is_in_x_range(px + w - 1)
        || !buf.is_in_y_range(py + h - 1)
    {
        return Err("Out of Range");
    }
    for y in py..py + h {
        for x in px..px + w {
            unsafe {
                unchecked_draw_point(buf, color, x, y);
            }
        }
    }
    Ok(())
}

fn calc_slope_point(da: i64, db: i64, ia: i64) -> Option<i64> {
    if da < db {
        None
    } else if da == 0 {
        Some(0)
    } else if (0..=da).contains(&ia) {
        Some((2 * db * ia + da) / da / 2)
    } else {
        None
    }
}

pub fn draw_line<T: Bitmap>(
    buf: &mut T,
    color: u32,
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
) -> Result<()> {
    if !buf.is_in_x_range(x0)
        || !buf.is_in_x_range(x1)
        || !buf.is_in_y_range(y0)
        || !buf.is_in_y_range(y1)
    {
        return Err("Out of Range");
    }
    let dx = (x1 - x0).abs();
    let sx = (x1 - x0).signum();
    let dy = (y1 - y0).abs();
    let sy = (y1 - y0).signum();
    if dx >= dy {
        for (rx, ry) in (0..dx)
            .flat_map(|rx| calc_slope_point(dx, dy, rx).map(|ry| (rx, ry)))
        {
            draw_point(buf, color, x0 + rx * sx, y0 + ry * sy)?;
        }
    } else {
        for (rx, ry) in (0..dy)
            .flat_map(|ry| calc_slope_point(dy, dx, ry).map(|rx| (rx, ry)))
        {
            draw_point(buf, color, x0 + rx * sx, y0 + ry * sy)?;
        }
    }
    Ok(())
}

/// Returns the glyph width in pixels.
pub fn draw_font_fg<T: Bitmap>(
    buf: &mut T,
    x: i64,
    y: i64,
    color: u32,
    c: char,
) -> i64 {
    if let Some(font) = lookup_font_8x16(c) {
        for (dy, row) in font.iter().enumerate() {
            for (dx, pixel) in row.iter().enumerate() {
                let color = match pixel {
                    '*' => color,
                    _ => continue,
                };
                let _ = draw_point(buf, color, x + dx as i64, y + dy as i64);
            }
        }
        8
    } else if let Some(font) = lookup_font_16x16(c) {
        for (dy, row) in font.iter().enumerate() {
            for (dx, pixel) in row.iter().enumerate() {
                let color = match pixel {
                    '#' => color,
                    _ => continue,
                };
                let _ = draw_point(buf, color, x + dx as i64, y + dy as i64);
            }
        }
        16
    } else {
        0
    }
}

pub fn draw_str_fg<T: Bitmap>(
    buf: &mut T,
    mut x: i64,
    y: i64,
    color: u32,
    s: &str,
) {
    for c in s.chars() {
        let dx = draw_font_fg(buf, x, y, color, c);
        x += dx;
    }
}

pub fn draw_test_pattern<T: Bitmap>(buf: &mut T) {
    let w = 128;
    let left = buf.width() - w - 1;
    let colors = [0x000000, 0xff0000, 0x00ff00, 0x0000ff];
    let h = 64;
    for (i, c) in colors.iter().enumerate() {
        let y = i as i64 * h;
        fill_rect(buf, *c, left, y, h, h).expect("fill_rect failed");
        fill_rect(buf, !*c, left + h, y, h, h).expect("fill_rect failed");
    }
    let points = [(0, 0), (0, w), (w, 0), (w, w)];
    for (x0, y0) in points.iter() {
        for (x1, y1) in points.iter() {
            let _ = draw_line(buf, 0xffffff, left + *x0, *y0, left + *x1, *y1);
        }
    }
    draw_str_fg(buf, left, h * colors.len() as i64, 0x00ff00, "0123456789");
    draw_str_fg(buf, left, h * colors.len() as i64 + 16, 0x00ff00, "ABCDEF");
}

pub fn draw_button<T: Bitmap>(
    buf: &mut T,
    left: i64,
    top: i64,
    w: i64,
    h: i64,
    fgc: u32,
    is_pressed: bool,
) -> Result<()> {
    fill_rect(buf, fgc, left, top, w, h)?;
    let right = left + w - 1;
    let bottom = top + h - 1;
    draw_line(buf, 0xffffff * !is_pressed as u32, left, top, right, top)?;
    draw_line(buf, 0xffffff * !is_pressed as u32, left, top, left, bottom)?;
    draw_line(buf, 0xffffff * is_pressed as u32, right, bottom, right, top)?;
    draw_line(
        buf,
        0xffffff * is_pressed as u32,
        right,
        bottom,
        left,
        bottom,
    )?;
    Ok(())
}
#[cfg(test)]
mod button_tests {
    use super::draw_button;
    use super::fill_rect;
    use super::Bitmap;
    use crate::bitmap::BitmapBuffer;

    const BG: u32 = 0x123456;
    const FACE: u32 = 0xc6c6c6;

    // A button of 6x4 pixels at (1, 1), on a background of BG.
    fn new_button(is_pressed: bool) -> BitmapBuffer {
        let mut buf = BitmapBuffer::new(8, 8, 8);
        fill_rect(&mut buf, BG, 0, 0, 8, 8).unwrap();
        draw_button(&mut buf, 1, 1, 6, 4, FACE, is_pressed).unwrap();
        buf
    }

    #[test_case]
    fn button_has_white_edges_at_top_left_and_black_ones_at_bottom_right() {
        let mut buf = new_button(false);
        let mut at = |x, y| buf.pixel_at_mut(x, y).copied().unwrap();
        assert_eq!(at(3, 1), 0xffffff);
        assert_eq!(at(1, 2), 0xffffff);
        assert_eq!(at(6, 3), 0x000000);
        assert_eq!(at(3, 4), 0x000000);
        assert_eq!(at(3, 2), FACE);
        assert_eq!(at(0, 0), BG);
        assert_eq!(at(7, 5), BG);
    }

    #[test_case]
    fn pressed_button_swaps_the_white_edges_and_the_black_ones() {
        let mut buf = new_button(true);
        let mut at = |x, y| buf.pixel_at_mut(x, y).copied().unwrap();
        assert_eq!(at(3, 1), 0x000000);
        assert_eq!(at(1, 2), 0x000000);
        assert_eq!(at(6, 3), 0xffffff);
        assert_eq!(at(3, 4), 0xffffff);
        assert_eq!(at(3, 2), FACE);
    }
}

// Where the writer is within an ANSI escape sequence. Kept across
// write_str calls, since fmt::write may hand over one sequence in
// several pieces.
#[derive(Clone, Copy)]
enum EscapeState {
    Ground,
    // Just after ESC.
    Escape,
    // After ESC '[', accumulating a numeric parameter.
    Csi { param: u32 },
}

pub struct BitmapTextWriter<'a, T> {
    buf: &'a Mutex<T>,
    // How many lines at the bottom of the bitmap the text goes to.
    // None is for the whole bitmap.
    lines: Option<i64>,
    cursor_x: i64,
    cursor_y: i64,
    underline: bool,
    esc: EscapeState,
}
impl<'a, T: Bitmap> BitmapTextWriter<'a, T> {
    pub const fn new(buf: &'a Mutex<T>) -> Self {
        Self {
            buf,
            lines: None,
            cursor_x: 0,
            cursor_y: 0,
            underline: false,
            esc: EscapeState::Ground,
        }
    }
    /// Makes a writer that keeps its text in the `lines` lines at the
    /// bottom of the bitmap, and leaves the rest of it to others.
    pub const fn new_at_bottom(buf: &'a Mutex<T>, lines: i64) -> Self {
        let mut writer = Self::new(buf);
        writer.lines = Some(lines);
        writer
    }
    /// The top-left pixel of the cell the next char will be drawn in.
    pub fn cursor(&self) -> (i64, i64) {
        (self.cursor_x, self.cursor_y)
    }
    // The y of the first line of the text in a bitmap that is `h`
    // pixels high.
    fn top_in(&self, h: i64) -> i64 {
        match self.lines {
            Some(lines) => (h - lines * 16).max(0),
            None => 0,
        }
    }
    /// The y of the first line of the text. The line after the last
    /// one is this line again.
    pub fn top(&self) -> i64 {
        let h = self.buf.lock().height();
        self.top_in(h)
    }
    // Applies one SGR (Select Graphic Rendition) parameter. Only the
    // underline switch is understood; everything else is ignored.
    fn apply_sgr(&mut self, param: u32) {
        match param {
            0 | 24 => self.underline = false,
            4 => self.underline = true,
            _ => {}
        }
    }
    // Feeds c to the escape sequence parser. Returns true when c was
    // part of a sequence and must not be drawn.
    fn consume_escape(&mut self, c: char) -> bool {
        match self.esc {
            EscapeState::Ground => {
                if c == '\x1b' {
                    self.esc = EscapeState::Escape;
                }
                c == '\x1b'
            }
            EscapeState::Escape => {
                // Only CSI (ESC '[') sequences are understood.
                self.esc = if c == '[' {
                    EscapeState::Csi { param: 0 }
                } else {
                    EscapeState::Ground
                };
                true
            }
            // A newline or Backspace inside a sequence abandons it and
            // is handled as usual.
            EscapeState::Csi { .. } if c == '\n' || c == '\x08' => {
                self.esc = EscapeState::Ground;
                false
            }
            EscapeState::Csi { param } => {
                self.esc = match c {
                    '0'..='9' => EscapeState::Csi {
                        param: param
                            .saturating_mul(10)
                            .saturating_add(c.to_digit(10).unwrap_or(0)),
                    },
                    ';' => {
                        self.apply_sgr(param);
                        EscapeState::Csi { param: 0 }
                    }
                    'm' => {
                        self.apply_sgr(param);
                        EscapeState::Ground
                    }
                    // Any other final byte ends a sequence we don't
                    // support.
                    _ => EscapeState::Ground,
                };
                true
            }
        }
    }
    fn adjust_cursor_pos_pre(&mut self, next_glyph_width: i64) -> bool {
        let mut adjusted = false;
        let (w, h) = {
            let bmp = self.buf.lock();
            (bmp.width(), bmp.height())
        };
        if self.cursor_x + next_glyph_width > w {
            self.cursor_x = 0;
            self.cursor_y += 16;
            adjusted = true;
        }
        let top = self.top_in(h);
        if self.cursor_y >= h || self.cursor_y < top {
            self.cursor_y = top;
            adjusted = true;
        }
        adjusted
    }
    fn adjust_cursor_pos(&mut self) -> bool {
        let mut adjusted = false;
        let (w, h) = {
            let bmp = self.buf.lock();
            (bmp.width(), bmp.height())
        };
        if self.cursor_x < 0 {
            self.cursor_x = 0;
            adjusted = true;
        }
        if self.cursor_x >= w {
            self.cursor_x = 0;
            self.cursor_y += 16;
            adjusted = true;
        }
        let top = self.top_in(h);
        if self.cursor_y >= h || self.cursor_y < top {
            self.cursor_y = top;
            adjusted = true;
        }
        adjusted
    }
}
impl<'a, T: Bitmap> fmt::Write for BitmapTextWriter<'a, T> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let w = self.buf.lock().width();
        for c in s.chars() {
            // Escape sequences change how later chars are drawn, so
            // they must be taken out before c could be looked up as a
            // glyph.
            if self.consume_escape(c) {
                continue;
            }
            if c == '\n' {
                self.cursor_y += 16;
                self.cursor_x = 0;
                self.adjust_cursor_pos();
                fill_rect(
                    &mut *self.buf.lock(),
                    0x000000,
                    0,
                    self.cursor_y,
                    w,
                    16,
                )
                .or(Err(fmt::Error))?;
                continue;
            } else if c == '\x08' {
                self.cursor_x -= 8;
                self.adjust_cursor_pos();
                fill_rect(
                    &mut *self.buf.lock(),
                    0x000000,
                    self.cursor_x,
                    self.cursor_y,
                    8,
                    16,
                )
                .or(Err(fmt::Error))?;
                continue;
            }
            let gw = get_glyph_width(c);
            if self.adjust_cursor_pos_pre(gw) {
                fill_rect(
                    &mut *self.buf.lock(),
                    0x000000,
                    0,
                    self.cursor_y,
                    w,
                    16,
                )
                .or(Err(fmt::Error))?;
            }

            let dx = draw_font_fg(
                &mut *self.buf.lock(),
                self.cursor_x,
                self.cursor_y,
                0xffffff,
                c,
            );
            // The underline is the bottom pixel row of the glyph cell;
            // Backspace's 8x16 erase wipes it along with the glyph.
            if self.underline && dx > 0 {
                fill_rect(
                    &mut *self.buf.lock(),
                    0xffffff,
                    self.cursor_x,
                    self.cursor_y + 15,
                    dx,
                    1,
                )
                .or(Err(fmt::Error))?;
            }
            self.cursor_x += dx;
            if self.adjust_cursor_pos() {
                fill_rect(
                    &mut *self.buf.lock(),
                    0x000000,
                    0,
                    self.cursor_y,
                    w,
                    16,
                )
                .or(Err(fmt::Error))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod text_writer_tests;

#[cfg(test)]
mod font_drawing_tests {
    use super::*;
    use crate::bitmap::BitmapBuffer;

    const FG: u32 = 0xffffff;

    fn new_bitmap(width: i64) -> BitmapBuffer {
        BitmapBuffer::new(width, 16, width)
    }

    fn count_fg_pixels(buf: &mut BitmapBuffer, x0: i64, x1: i64) -> usize {
        let mut n = 0;
        for y in 0..buf.height() {
            for x in x0..x1 {
                if matches!(buf.pixel_at_mut(x, y), Some(&mut c) if c == FG) {
                    n += 1;
                }
            }
        }
        n
    }

    #[test_case]
    fn draw_font_fg_returns_8_for_an_ascii_glyph() {
        let mut buf = new_bitmap(32);
        assert_eq!(draw_font_fg(&mut buf, 0, 0, FG, 'A'), 8);
        assert!(count_fg_pixels(&mut buf, 0, 8) > 0);
        assert_eq!(count_fg_pixels(&mut buf, 8, 32), 0);
    }

    #[test_case]
    fn draw_font_fg_returns_16_for_a_wide_glyph() {
        let mut buf = new_bitmap(32);
        assert_eq!(draw_font_fg(&mut buf, 0, 0, FG, '日'), 16);
        assert!(count_fg_pixels(&mut buf, 8, 16) > 0);
        assert_eq!(count_fg_pixels(&mut buf, 16, 32), 0);
    }

    #[test_case]
    fn draw_font_fg_returns_0_for_a_glyph_not_in_the_font() {
        // U+FFFF is a noncharacter: it is permanently unassigned, so no
        // font will ever have a glyph for it.
        const NO_GLYPH: char = '\u{FFFF}';
        let mut buf = new_bitmap(32);
        assert_eq!(draw_font_fg(&mut buf, 0, 0, FG, NO_GLYPH), 0);
        assert_eq!(count_fg_pixels(&mut buf, 0, 32), 0);
    }

    // Asserts that draw_str_fg puts each glyph of s exactly where drawing
    // it alone at the given x would: same pixels, nothing else.
    fn assert_glyph_layout(s: &str, offsets: &[i64]) {
        let mut drawn = new_bitmap(64);
        draw_str_fg(&mut drawn, 0, 0, FG, s);
        let mut expected = new_bitmap(64);
        for (c, &x) in s.chars().zip(offsets) {
            draw_font_fg(&mut expected, x, 0, FG, c);
        }
        assert_eq!(drawn, expected);
    }

    #[test_case]
    fn draw_str_fg_lays_out_glyphs_left_to_right() {
        assert_glyph_layout("", &[]);
        assert_glyph_layout("A", &[0]);
        assert_glyph_layout("日", &[0]);
        assert_glyph_layout("AA", &[0, 8]);
        assert_glyph_layout("A日", &[0, 8]);
        assert_glyph_layout("日A", &[0, 16]);
        assert_glyph_layout("日日", &[0, 16]);
        assert_glyph_layout("AAA", &[0, 8, 16]);
        assert_glyph_layout("AA日", &[0, 8, 16]);
        assert_glyph_layout("A日A", &[0, 8, 24]);
        assert_glyph_layout("A日日", &[0, 8, 24]);
        assert_glyph_layout("日AA", &[0, 16, 24]);
        assert_glyph_layout("日A日", &[0, 16, 24]);
        assert_glyph_layout("日日A", &[0, 16, 32]);
        assert_glyph_layout("日日日", &[0, 16, 32]);
    }

    #[test_case]
    fn draw_str_fg_clips_glyphs_at_the_right_edge() {
        // A glyph that starts past the right edge draws nothing at all.
        let mut two = new_bitmap(16);
        draw_str_fg(&mut two, 0, 0, FG, "日日");
        let mut one = new_bitmap(16);
        draw_str_fg(&mut one, 0, 0, FG, "日");
        assert_eq!(two, one);

        // A glyph that straddles the edge draws the part that fits.
        let mut half = new_bitmap(24);
        draw_str_fg(&mut half, 0, 0, FG, "日日");
        assert!(count_fg_pixels(&mut half, 16, 24) > 0);
    }
}

#[cfg(test)]
mod bmp_text_writer_tests {
    use super::*;
    use crate::bitmap::BitmapBuffer;
    use core::fmt::Write;

    #[test_case]
    fn create_writer() {
        let bmp = Mutex::new(BitmapBuffer::new(24, 32, 24));
        let writer = BitmapTextWriter::new(&bmp);
        assert_eq!(writer.cursor_x, 0);
        assert_eq!(writer.cursor_y, 0);
    }

    #[test_case]
    fn write_advances_cursor() {
        // On a 24x32 bitmap: an ASCII glyph is 8px wide, a wide glyph
        // is 16px, so 3 ASCII chars (or 24px worth) wrap to the next
        // 16px-tall line, and 32px of height wraps back to the top.
        // (input, expected cursor_x, expected cursor_y)
        let cases: &[(&str, i64, i64)] = &[
            ("A", 8, 0),
            ("あ", 16, 0),
            ("ああ", 16, 16), // wide-wide: the second one wraps
            ("AAA", 0, 16),   // the third ASCII char wraps
            ("AAAA", 8, 16),
            ("Aあ", 0, 16), // 8 + 16 > 24: the wide glyph wraps
            ("あA", 0, 16),
            ("AAAAAA", 0, 0), // wraps twice: back to the top line
            ("あああ", 16, 0),
        ];
        for (s, x, y) in cases {
            let bmp = Mutex::new(BitmapBuffer::new(24, 32, 24));
            let mut writer = BitmapTextWriter::new(&bmp);
            write!(writer, "{s}").unwrap();
            assert_eq!(writer.cursor_x, *x, "input: {s:?}");
            assert_eq!(writer.cursor_y, *y, "input: {s:?}");
        }
    }

    // One text line, wide enough that nothing below wraps.
    fn new_line_bmp() -> Mutex<BitmapBuffer> {
        Mutex::new(BitmapBuffer::new(64, 16, 64))
    }

    #[test_case]
    fn sgr_survives_split_write_str_calls() {
        let bmp = new_line_bmp();
        let mut writer = BitmapTextWriter::new(&bmp);
        for piece in ["\x1b", "[4", "mA"] {
            writer.write_str(piece).unwrap();
        }
        assert!(writer.underline);
        assert_eq!(writer.cursor_x, 8);
        for piece in ["\x1b[2", "4m"] {
            writer.write_str(piece).unwrap();
        }
        assert!(!writer.underline);
        assert_eq!(writer.cursor_x, 8);
    }

    #[test_case]
    fn sgr_whole_and_split_input_produce_identical_pixels() {
        let whole = new_line_bmp();
        BitmapTextWriter::new(&whole)
            .write_str("\x1b[4m日\x1b[24mA")
            .unwrap();
        let split = new_line_bmp();
        let mut writer = BitmapTextWriter::new(&split);
        for piece in ["\x1b", "[", "4", "m日", "\x1b[2", "4", "mA"] {
            writer.write_str(piece).unwrap();
        }
        assert_eq!(*whole.lock(), *split.lock());
    }

    #[test_case]
    fn underline_spans_ascii_and_wide_glyphs() {
        let drawn = new_line_bmp();
        BitmapTextWriter::new(&drawn)
            .write_str("\x1b[4mA日")
            .unwrap();
        // Same as the plain text plus a line under its 8 + 16 pixels.
        let expected = new_line_bmp();
        BitmapTextWriter::new(&expected).write_str("A日").unwrap();
        fill_rect(&mut *expected.lock(), 0xffffff, 0, 15, 24, 1).unwrap();
        assert_eq!(*drawn.lock(), *expected.lock());
    }

    #[test_case]
    fn two_backspaces_erase_wide_glyph_and_underline() {
        let bmp = new_line_bmp();
        let mut writer = BitmapTextWriter::new(&bmp);
        writer.write_str("\x1b[4m日\x08\x08").unwrap();
        assert_eq!(writer.cursor_x, 0);
        assert_eq!(*bmp.lock(), *new_line_bmp().lock());
    }

    #[test_case]
    fn writer_at_bottom_keeps_the_rows_above_its_lines() {
        // A bitmap of three text lines, of which the writer has the
        // two at the bottom.
        let new_bmp = || Mutex::new(BitmapBuffer::new(24, 48, 24));
        let bmp = new_bmp();
        fill_rect(&mut *bmp.lock(), 0x00ff00, 0, 0, 24, 48).unwrap();
        let mut writer = BitmapTextWriter::new_at_bottom(&bmp, 2);
        assert_eq!(writer.top(), 16);
        // The first char goes to the first line of the two, which is
        // cleared for it.
        writer.write_str("A").unwrap();
        assert_eq!(writer.cursor(), (8, 16));
        // The line after the last one is the first one again.
        for (s, cursor) in [("\n", (0, 32)), ("B\n", (0, 16)), ("C", (8, 16))] {
            writer.write_str(s).unwrap();
            assert_eq!(writer.cursor(), cursor, "{s:?}");
        }
        // The same text in a bitmap of two lines, with the green
        // line that the writer has not touched over it.
        let lines = new_bmp();
        BitmapTextWriter::new(&lines).write_str("C\nB").unwrap();
        let expected = new_bmp();
        fill_rect(&mut *expected.lock(), 0x00ff00, 0, 0, 24, 16).unwrap();
        for y in 0..32 {
            for x in 0..24 {
                let color = *lines.lock().pixel_at_mut(x, y).unwrap();
                *expected.lock().pixel_at_mut(x, y + 16).unwrap() = color;
            }
        }
        assert_eq!(*bmp.lock(), *expected.lock());
        // More lines than the bitmap has are the whole bitmap.
        assert_eq!(BitmapTextWriter::new_at_bottom(&bmp, 4).top(), 0);
        assert_eq!(BitmapTextWriter::new(&bmp).top(), 0);
    }

    #[test_case]
    fn unsupported_csi_does_not_draw_parameter_text() {
        let bmp = new_line_bmp();
        let mut writer = BitmapTextWriter::new(&bmp);
        writer.write_str("\x1b[2J").unwrap();
        assert_eq!(writer.cursor_x, 0);
        assert_eq!(*bmp.lock(), *new_line_bmp().lock());
    }

    #[test_case]
    fn sgr_does_not_advance_cursor() {
        let bmp = new_line_bmp();
        let mut writer = BitmapTextWriter::new(&bmp);
        writer.write_str("\x1b[4m\x1b[0;24m").unwrap();
        assert_eq!(writer.cursor_x, 0);
        assert_eq!(writer.cursor_y, 0);
        assert_eq!(*bmp.lock(), *new_line_bmp().lock());
    }
}

/// A non-empty i64 scalar range, for graphics operations
#[derive(PartialEq, Eq, Debug, Clone)]
pub struct ScalarRange {
    pub range: Range<i64>,
}
impl ScalarRange {
    pub fn new(start: i64, end: i64) -> Option<Self> {
        let range = start..end;
        if range.is_empty() {
            None
        } else {
            Some(Self { range })
        }
    }
    pub fn intersection(&self, another: &Self) -> Option<Self> {
        let range = max(self.range.start, another.range.start)
            ..min(self.range.end, another.range.end);
        Self::new(range.start, range.end)
    }
    pub fn start(&self) -> i64 {
        self.range.start
    }
    pub fn end(&self) -> i64 {
        self.range.end
    }
}
#[cfg(test)]
mod scalar_range_tests {
    use super::ScalarRange;
    #[test_case]
    fn creates_range() {
        let r = ScalarRange::new(0, 0);
        assert!(r.is_none());
        let r = ScalarRange::new(1, 0);
        assert!(r.is_none());
        let r = ScalarRange::new(0, 1).unwrap();
        assert_eq!(r.start(), 0);
        assert_eq!(r.end(), 1);
    }
    #[test_case]
    fn intersections() {
        let a = ScalarRange::new(2, 3).unwrap();
        let b = ScalarRange::new(1, 2).unwrap();
        let c = ScalarRange::new(3, 4).unwrap();
        let d = ScalarRange::new(1, 4).unwrap();
        let e = ScalarRange::new(0, 2).unwrap();
        let f = ScalarRange::new(3, 5).unwrap();

        assert!(a.intersection(&a).unwrap() == a);
        assert!(a.intersection(&b).is_none());
        assert!(a.intersection(&c).is_none());
        assert!(a.intersection(&d).unwrap() == a);
        assert!(a.intersection(&e).is_none());
        assert!(a.intersection(&f).is_none());
    }
}

#[derive(PartialEq, Eq, Debug)]
pub struct Rect {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}
impl Rect {
    pub fn new(x: i64, y: i64, w: i64, h: i64) -> Option<Rect> {
        if w < 0 || h < 0 {
            None
        } else {
            Some(Self { x, y, w, h })
        }
    }
    pub fn x(&self) -> i64 {
        self.x
    }
    pub fn y(&self) -> i64 {
        self.y
    }
    pub fn w(&self) -> i64 {
        self.w
    }
    pub fn h(&self) -> i64 {
        self.h
    }
    /// The ranges that the Rect covers on each axis, or None when
    /// its width or height is 0 and so it covers nothing.
    pub fn frame_ranges(&self) -> Option<(ScalarRange, ScalarRange)> {
        Some((
            ScalarRange::new(self.x, self.x + self.w)?,
            ScalarRange::new(self.y, self.y + self.h)?,
        ))
    }
    pub fn intersection(&self, another: &Self) -> Option<Rect> {
        let (rx0, ry0) = self.frame_ranges()?;
        let (rx1, ry1) = another.frame_ranges()?;
        let rx = rx0.intersection(&rx1)?;
        let ry = ry0.intersection(&ry1)?;
        let x = rx.start();
        let w = rx.end() - rx.start();
        let y = ry.start();
        let h = ry.end() - ry.start();
        Some(Self { x, y, w, h })
    }
    pub fn contains_point(&self, x: i64, y: i64) -> bool {
        self.frame_ranges().is_some_and(|(rx, ry)| {
            rx.range.contains(&x) && ry.range.contains(&y)
        })
    }
}

#[cfg(test)]
mod rect_tests {
    use super::Rect;

    #[test_case]
    fn creates_rect() {
        let r = Rect::new(0, 0, 0, 0).unwrap();
        assert_eq!(r.x(), 0);
        assert_eq!(r.y(), 0);
        assert_eq!(r.w(), 0);
        assert_eq!(r.h(), 0);

        let r = Rect::new(1, 2, 3, 4).unwrap();
        assert_eq!(r.x(), 1);
        assert_eq!(r.y(), 2);
        assert_eq!(r.w(), 3);
        assert_eq!(r.h(), 4);

        let r = Rect::new(-1, -2, 3, 4).unwrap();
        assert_eq!(r.x(), -1);
        assert_eq!(r.y(), -2);
        assert_eq!(r.w(), 3);
        assert_eq!(r.h(), 4);
    }
    #[test_case]
    fn fails_to_create_negative_sized_rect() {
        assert!(Rect::new(0, 0, -1, 0).is_none());
        assert!(Rect::new(0, 0, 0, -1).is_none());
        assert!(Rect::new(0, 0, -1, -1).is_none());
    }
    #[test_case]
    fn calc_intersection() {
        let r1 = Rect::new(0, 0, 1, 1).unwrap();
        let self_intersect = r1.intersection(&r1).unwrap();
        assert_eq!(self_intersect, r1);
    }
    #[test_case]
    fn intersection_is_the_part_that_two_rects_share() {
        let a = Rect::new(0, 0, 4, 4).unwrap();
        let b = Rect::new(2, 1, 4, 4).unwrap();
        let shared = Rect::new(2, 1, 2, 3).unwrap();
        assert_eq!(a.intersection(&b).unwrap(), shared);
        assert_eq!(b.intersection(&a).unwrap(), shared);
        // Rects that only touch at an edge share nothing.
        let next = Rect::new(4, 0, 4, 4).unwrap();
        assert!(a.intersection(&next).is_none());
    }
    #[test_case]
    fn contains_point_excludes_the_right_and_bottom_edges() {
        // This Rect covers 1..4 on the x axis and 2..6 on the y axis.
        let r = Rect::new(1, 2, 3, 4).unwrap();
        assert!(r.contains_point(1, 2));
        assert!(r.contains_point(3, 5));
        assert!(!r.contains_point(0, 2));
        assert!(!r.contains_point(1, 1));
        assert!(!r.contains_point(4, 5));
        assert!(!r.contains_point(3, 6));
    }
    #[test_case]
    fn empty_rect_covers_nothing() {
        let empty = Rect::new(1, 1, 0, 4).unwrap();
        let r = Rect::new(0, 0, 4, 4).unwrap();
        assert!(!empty.contains_point(1, 1));
        assert!(empty.intersection(&r).is_none());
        assert!(r.intersection(&empty).is_none());
    }
}
