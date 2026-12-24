//! A picture that an app keeps in its own memory, and the functions
//! that draw on it.
extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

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
}
