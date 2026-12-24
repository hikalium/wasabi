//! A picture with its place on the screen.
use crate::bitmap::BitmapBuffer;
use crate::rect::Rect;
use crate::sys::api::SystemApi;
use crate::sys::Api;

/// A bitmap whose top left corner goes to (x, y) of the screen. An
/// app draws on the bitmap first, and what it drew comes out on the
/// screen when the sheet is flushed.
#[derive(PartialEq, Eq, Debug)]
pub struct Sheet {
    x: i64,
    y: i64,
    bitmap: BitmapBuffer,
}
impl Sheet {
    /// `rect` is where the sheet is on the screen.
    pub fn new(rect: Rect) -> Self {
        Self {
            x: rect.x(),
            y: rect.y(),
            bitmap: BitmapBuffer::new(rect.w(), rect.h()),
        }
    }
    /// Moves the sheet. The screen stays as it is until the next
    /// flush.
    pub fn set_position(&mut self, x: i64, y: i64) {
        self.x = x;
        self.y = y;
    }
    pub fn x(&self) -> i64 {
        self.x
    }
    pub fn y(&self) -> i64 {
        self.y
    }
    pub fn width(&self) -> i64 {
        self.bitmap.width()
    }
    pub fn height(&self) -> i64 {
        self.bitmap.height()
    }
    /// Returns where the sheet is on the screen.
    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.width(), self.height())
            .expect("the size of a bitmap is not negative")
    }
    pub fn bitmap(&mut self) -> &mut BitmapBuffer {
        &mut self.bitmap
    }
    /// Calls `draw_point` with the place on the screen and the color
    /// of every pixel of the sheet that is in `area` of the screen.
    /// A test passes a function that only keeps the points, because
    /// there is no screen where the tests run.
    fn for_each_pixel_in(
        &self,
        area: &Rect,
        mut draw_point: impl FnMut(i64, i64, u32),
    ) {
        let Some(area) = self.rect().intersection(area) else {
            return;
        };
        for y in area.y()..area.y() + area.h() {
            for x in area.x()..area.x() + area.w() {
                if let Some(color) =
                    self.bitmap.pixel_at(x - self.x, y - self.y)
                {
                    draw_point(x, y, color);
                }
            }
        }
    }
    /// Draws the part of the sheet that is in `area` of the screen.
    pub fn flush_area(&self, area: Rect) {
        self.for_each_pixel_in(&area, |x, y, color| {
            Api::draw_point(x, y, color);
        });
    }
    /// Draws the whole sheet on the screen.
    pub fn flush(&self) {
        self.flush_area(self.rect());
    }
}

#[cfg(test)]
mod tests {
    extern crate alloc;

    use super::Sheet;
    use crate::bitmap::bitmap_draw_rect;
    use crate::bitmap::BitmapBuffer;
    use crate::rect::Rect;
    use alloc::vec::Vec;

    /// A sheet of 3x2 pixels at (2, 1) of the screen, with the
    /// color 0x10 * y + x at (x, y) of its bitmap.
    fn new_sheet() -> Sheet {
        let mut sheet = Sheet::new(Rect::new(2, 1, 3, 2).unwrap());
        for y in 0..2 {
            for x in 0..3 {
                *sheet.bitmap().pixel_at_mut(x, y).unwrap() =
                    (0x10 * y + x) as u32;
            }
        }
        sheet
    }
    /// Returns the points that the sheet draws for `area`.
    fn drawn_points(sheet: &Sheet, area: Rect) -> Vec<(i64, i64, u32)> {
        let mut points = Vec::new();
        sheet
            .for_each_pixel_in(&area, |x, y, color| points.push((x, y, color)));
        points
    }

    #[test]
    fn new_sheet_has_a_black_bitmap_of_its_size() {
        let mut sheet = Sheet::new(Rect::new(2, 1, 3, 2).unwrap());
        assert_eq!((sheet.x(), sheet.y()), (2, 1));
        assert_eq!((sheet.width(), sheet.height()), (3, 2));
        assert_eq!(sheet.rect(), Rect::new(2, 1, 3, 2).unwrap());
        assert_eq!(*sheet.bitmap(), BitmapBuffer::new(3, 2));
    }
    #[test]
    fn whole_sheet_is_drawn_at_its_place_on_the_screen() {
        let sheet = new_sheet();
        assert_eq!(
            drawn_points(&sheet, sheet.rect()),
            [
                (2, 1, 0x00),
                (3, 1, 0x01),
                (4, 1, 0x02),
                (2, 2, 0x10),
                (3, 2, 0x11),
                (4, 2, 0x12),
            ]
        );
    }
    #[test]
    fn only_the_part_in_the_area_is_drawn() {
        let sheet = new_sheet();
        let area = Rect::new(3, 2, 10, 10).unwrap();
        assert_eq!(drawn_points(&sheet, area), [(3, 2, 0x11), (4, 2, 0x12)]);
        let area = Rect::new(0, 0, 3, 2).unwrap();
        assert_eq!(drawn_points(&sheet, area), [(2, 1, 0x00)]);
        let area = Rect::new(5, 1, 3, 2).unwrap();
        assert_eq!(drawn_points(&sheet, area), []);
    }
    #[test]
    fn sheet_that_moved_is_drawn_at_the_new_place() {
        let mut sheet = new_sheet();
        sheet.set_position(-1, 7);
        assert_eq!(sheet.rect(), Rect::new(-1, 7, 3, 2).unwrap());
        let area = Rect::new(-1, 7, 1, 2).unwrap();
        assert_eq!(drawn_points(&sheet, area), [(-1, 7, 0x00), (-1, 8, 0x10)]);
    }
    #[test]
    fn sheets_are_equal_when_place_and_pixels_are_equal() {
        let mut sheet = new_sheet();
        assert_eq!(sheet, new_sheet());
        bitmap_draw_rect(sheet.bitmap(), 0xff0000, 0, 0, 1, 1).unwrap();
        assert_ne!(sheet, new_sheet());
    }
}
