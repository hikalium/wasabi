#![no_std]
#![no_main]

use noli::prelude::*;

fn draw_line(from: (i64, i64), to: (i64, i64), color: u32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let steps = dx.abs().max(dy.abs()).max(1);
    for i in 0..=steps {
        Api::draw_point(
            from.0 + dx * i / steps,
            from.1 + dy * i / steps,
            color,
        );
    }
}

fn main() {
    println!("Drag the mouse to draw. q ends this app.");
    // Where the stroke has come to, while the left button is down.
    let mut stroke_at: Option<(i64, i64)> = None;
    loop {
        if Api::read_key() == Some('q') {
            return;
        }
        let Some(e) = Api::get_mouse_cursor_info() else {
            continue;
        };
        if !e.button.l() {
            stroke_at = None;
            continue;
        }
        let to = (e.position.x, e.position.y);
        draw_line(stroke_at.unwrap_or(to), to, 0xffff00);
        stroke_at = Some(to);
    }
}

entry_point!(main);
