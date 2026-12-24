#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use noli::args;
use noli::error::Error;
use noli::net::lookup_host;
use noli::net::TcpStream;
use noli::prelude::*;

/// Asks the HTTP server at `port` of `host` for `path`, and returns
/// everything that it has sent back.
fn get(host: &str, port: u16, path: &str) -> Result<Vec<u8>> {
    let addrs = lookup_host(host)?;
    let addr = *addrs.first().ok_or(Error::Failed("No address"))?;
    let mut stream = TcpStream::connect((addr, port).into())?;
    // "Connection: close" asks the server to close the connection
    // after the response, which is how the end of it is told.
    let request = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host}\r\n\
         Connection: close\r\n\
         \r\n"
    );
    stream.write(request.as_bytes())?;
    let mut response = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf)? {
            0 => return Ok(response),
            len => response.extend_from_slice(&buf[..len]),
        }
    }
}

/// Gets a page from an HTTP server and prints the response as it is,
/// with its header. Succeeds when the status of the response is 200.
fn main() -> Result<()> {
    let args = args::from_env();
    if args.len() < 2 {
        println!("Usage: httpget <host> [port] [path]");
        return Ok(());
    }
    let port = match args.get(2) {
        Some(port) => port.parse().or(Err(Error::Failed("Bad port")))?,
        None => 80,
    };
    let path = args.get(3).copied().unwrap_or("/");
    let response = get(args[1], port, path)?;
    let response = String::from_utf8_lossy(&response);
    println!("{response}");
    // The response starts with a line such as "HTTP/1.1 200 OK".
    if response.split(' ').nth(1) != Some("200") {
        return Err(Error::Failed("The status is not 200"));
    }
    Ok(())
}

entry_point!(main);
