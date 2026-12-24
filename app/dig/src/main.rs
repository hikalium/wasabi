#![no_std]
#![no_main]

use noli::args;
use noli::net::lookup_host;
use noli::prelude::*;

/// Prints the IPv4 addresses of the hosts that are named in the
/// arguments, as the dig command of other OSes does with DNS.
fn main() -> Result<()> {
    let args = args::from_env();
    if args.len() < 2 {
        println!("Usage: dig <host> ...");
        return Ok(());
    }
    for host in &args[1..] {
        for addr in lookup_host(host)? {
            println!("{host} has address {addr}");
        }
    }
    Ok(())
}

entry_point!(main);
