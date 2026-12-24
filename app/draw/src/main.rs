#![no_std]
#![no_main]

use noli::prelude::*;

fn main() -> u64 {
    // A square in which red grows to the right and green grows
    // downward.
    const LEFT: i64 = 960;
    const TOP: i64 = 64;
    for y in 0..256 {
        for x in 0..256 {
            let color = (x as u32) << 16 | (y as u32) << 8;
            if Api::draw_point(LEFT + x, TOP + y, color) != 0 {
                return 1;
            }
        }
    }
    0
}

entry_point!(main);
