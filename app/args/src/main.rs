#![no_std]
#![no_main]

use noli::args;
use noli::prelude::*;

fn main() -> u64 {
    let args = args::from_env();
    for (i, arg) in args.iter().enumerate() {
        println!("args[{i}]: {arg}");
    }
    args.len() as u64
}

entry_point!(main);
