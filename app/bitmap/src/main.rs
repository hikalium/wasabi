#![no_std]
#![no_main]

use noli::bitmap::bitmap_draw_line;
use noli::bitmap::bitmap_draw_rect;
use noli::bitmap::bitmap_draw_string;
use noli::bitmap::BitmapBuffer;
use noli::prelude::*;

const WHITE: u32 = 0xffffff;
const BLACK: u32 = 0x000000;
const RED: u32 = 0xff0000;
const GREEN: u32 = 0x00ff00;
const BLUE: u32 = 0x0000ff;

// Where the picture goes on the screen, and its size.
const LEFT: i64 = 100;
const TOP: i64 = 100;
const WIDTH: i64 = 240;
const HEIGHT: i64 = 192;

fn draw_shapes(bitmap: &mut BitmapBuffer) -> Result<()> {
    bitmap_draw_rect(bitmap, BLUE, 10, 10, 60, 60)?;
    bitmap_draw_line(bitmap, RED, 80, 10, 140, 70)?;
    bitmap_draw_line(bitmap, GREEN, 140, 10, 80, 70)?;
    bitmap_draw_line(bitmap, BLACK, 150, 10, 160, 70)
}

fn draw_strings(bitmap: &mut BitmapBuffer) -> Result<()> {
    bitmap_draw_string(bitmap, BLACK, 10, 80, "WasabiOS", 1)?;
    bitmap_draw_string(bitmap, BLACK, 10, 100, "WasabiOS", 2)?;
    bitmap_draw_string(bitmap, BLACK, 10, 136, "WasabiOS", 3)
}

fn main() -> Result<()> {
    let mut bitmap = BitmapBuffer::new(WIDTH, HEIGHT);
    bitmap_draw_rect(&mut bitmap, WHITE, 0, 0, WIDTH, HEIGHT)?;
    draw_shapes(&mut bitmap)?;
    draw_strings(&mut bitmap)?;
    // Send the picture to the screen, one pixel at a time.
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            if let Some(color) = bitmap.pixel_at(x, y) {
                Api::draw_point(LEFT + x, TOP + y, color);
            }
        }
    }
    Ok(())
}

entry_point!(main);
