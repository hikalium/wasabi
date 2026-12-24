#![no_std]
#![no_main]

use noli::prelude::*;

fn main() {
    println!("Type something. q ends this app.");
    loop {
        let Some(c) = Api::read_key() else {
            continue;
        };
        println!("key: {c}");
        if c == 'q' {
            return;
        }
    }
}

entry_point!(main);
