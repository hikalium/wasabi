#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;
use noli::prelude::*;

fn main() -> u64 {
    let squares: Vec<u64> = (1..=10).map(|n| n * n).collect();
    let words: Vec<String> = squares.iter().map(|n| n.to_string()).collect();
    println!("{}", words.join(" "));
    squares.iter().sum()
}

entry_point!(main);
