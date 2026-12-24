#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::ToString;
use noli::bitmap::bitmap_draw_rect;
use noli::prelude::*;
use noli::rect::Rect;
use noli::sheet::Sheet;
use noli::window::StringSize;
use noli::window::Window;

const WHITE: u32 = 0xffffff;
const LIGHTGREY: u32 = 0xd3d3d3;
const GREY: u32 = 0x808080;
const BLACK: u32 = 0x000000;
const BLUE: u32 = 0x0000ff;
const RED: u32 = 0xff0000;

const WIDTH: i64 = 320;
const HEIGHT: i64 = 200;
const TOOLBAR_HEIGHT: i64 = 26;

fn new_window() -> Result<Window> {
    let mut window =
        Window::new("window".to_string(), WHITE, 100, 100, WIDTH, HEIGHT)?;
    window.fill_rect(LIGHTGREY, 0, 0, WIDTH, TOOLBAR_HEIGHT)?;
    window.draw_line(GREY, 0, TOOLBAR_HEIGHT, WIDTH - 1, TOOLBAR_HEIGHT)?;
    let size = StringSize::Medium;
    window.draw_string(BLACK, 5, 5, "q ends this app.", size, false)?;
    window.draw_string(BLUE, 5, 35, "Medium", size, true)?;
    window.draw_string(BLACK, 5, 60, "Large", StringSize::Large, false)?;
    window.draw_string(RED, 5, 100, "XLarge", StringSize::XLarge, false)?;
    Ok(window)
}

/// A red square that follows the mouse.
fn new_cursor() -> Result<Sheet> {
    let rect = Rect::new(0, 0, 10, 10).expect("the size is not negative");
    let mut cursor = Sheet::new(rect);
    bitmap_draw_rect(cursor.bitmap(), RED, 0, 0, 10, 10)?;
    Ok(cursor)
}

fn main() -> Result<()> {
    let window = new_window()?;
    let mut cursor = new_cursor()?;
    window.flush();
    while Api::read_key() != Some('q') {
        if let Some(e) = Api::get_mouse_cursor_info() {
            // Put back what the window has under the square, and
            // draw the square at the new place.
            window.flush_area(cursor.rect());
            cursor.set_position(e.position.x, e.position.y);
            cursor.flush();
        }
    }
    Ok(())
}

entry_point!(main);
