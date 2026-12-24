//! A rectangle on the screen or in a bitmap.
use core::cmp::max;
use core::cmp::min;

/// A rectangle of `w` x `h` pixels whose top left corner is at (x, y).
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub struct Rect {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}
impl Rect {
    /// Returns None when the width or the height is negative.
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
    /// Returns the part that both rectangles cover, or None when
    /// they share no pixel.
    pub fn intersection(&self, another: &Self) -> Option<Rect> {
        let left = max(self.x, another.x);
        let top = max(self.y, another.y);
        let right = min(self.x + self.w, another.x + another.w);
        let bottom = min(self.y + self.h, another.y + another.h);
        if left < right && top < bottom {
            Rect::new(left, top, right - left, bottom - top)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Rect;

    #[test]
    fn creates_rect() {
        let r = Rect::new(1, 2, 3, 4).unwrap();
        assert_eq!((r.x(), r.y(), r.w(), r.h()), (1, 2, 3, 4));
        let r = Rect::new(-1, -2, 0, 0).unwrap();
        assert_eq!((r.x(), r.y(), r.w(), r.h()), (-1, -2, 0, 0));
    }
    #[test]
    fn fails_to_create_negative_sized_rect() {
        assert!(Rect::new(0, 0, -1, 0).is_none());
        assert!(Rect::new(0, 0, 0, -1).is_none());
    }
    #[test]
    fn intersection_is_the_shared_part() {
        let a = Rect::new(0, 0, 4, 4).unwrap();
        let b = Rect::new(2, 1, 4, 2).unwrap();
        let shared = Rect::new(2, 1, 2, 2).unwrap();
        assert_eq!(a.intersection(&a), Some(a));
        assert_eq!(a.intersection(&b), Some(shared));
        assert_eq!(b.intersection(&a), Some(shared));
    }
    #[test]
    fn rects_that_only_touch_do_not_intersect() {
        let a = Rect::new(0, 0, 4, 4).unwrap();
        let right = Rect::new(4, 0, 4, 4).unwrap();
        let below = Rect::new(0, 4, 4, 4).unwrap();
        let empty = Rect::new(1, 1, 0, 4).unwrap();
        assert_eq!(a.intersection(&right), None);
        assert_eq!(a.intersection(&below), None);
        assert_eq!(a.intersection(&empty), None);
        assert_eq!(empty.intersection(&a), None);
    }
}
