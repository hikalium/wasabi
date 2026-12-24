//! The system calls on the machine that builds the apps. There is no
//! WasabiOS to call there, so the standard library does the work.
//! This is for the unit tests: it has only what they need.
extern crate std;

use crate::sys::api::RawIpV4Addr;
use crate::sys::api::SystemApi;
#[cfg(test)]
use std::cell::RefCell;
use std::io::Read;
use std::io::Write;
use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::TcpStream;
use std::net::ToSocketAddrs;
#[cfg(test)]
use std::string::String;
use std::sync::Mutex;
use std::vec::Vec;

// What the test on this thread has written with write_string.
#[cfg(test)]
std::thread_local! {
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Returns what the test has written so far, and forgets it.
#[cfg(test)]
pub fn take_output() -> String {
    OUTPUT.with(|output| output.take())
}

// The TCP connections that were opened on this machine. The handle of
// a connection is its index here.
static TCP_STREAMS: Mutex<Vec<TcpStream>> = Mutex::new(Vec::new());

/// Returns the connection of `handle`, as another TcpStream of the
/// same connection: reading may take long, and must not keep the
/// connections of the other tests locked.
fn tcp_stream(handle: i64) -> Option<TcpStream> {
    let streams = TCP_STREAMS.lock().unwrap();
    let index = usize::try_from(handle).ok()?;
    streams.get(index)?.try_clone().ok()
}

pub struct Api;
impl SystemApi for Api {
    fn exit(code: u64) -> ! {
        std::process::exit(code as i32)
    }
    #[cfg(not(test))]
    fn write_string(s: &str) -> u64 {
        std::print!("{s}");
        0
    }
    // A test checks what was written, so keep it instead.
    #[cfg(test)]
    fn write_string(s: &str) -> u64 {
        OUTPUT.with(|output| output.borrow_mut().push_str(s));
        0
    }
    fn noop() -> u64 {
        0
    }
    fn get_args_region() -> Option<&'static [u8]> {
        None
    }
    fn nslookup(host: &str, result: &mut [RawIpV4Addr]) -> i64 {
        let Ok(addrs) = (host, 0).to_socket_addrs() else {
            return -1;
        };
        let addrs = addrs.filter_map(|addr| match addr.ip() {
            IpAddr::V4(ip) => Some(ip.octets()),
            IpAddr::V6(_) => None,
        });
        let mut count = 0;
        for (dst, addr) in result.iter_mut().zip(addrs) {
            *dst = addr;
            count += 1;
        }
        count
    }
    fn open_tcp_socket(ip: RawIpV4Addr, port: u16) -> i64 {
        let Ok(stream) = TcpStream::connect((Ipv4Addr::from(ip), port)) else {
            return -1;
        };
        let mut streams = TCP_STREAMS.lock().unwrap();
        streams.push(stream);
        streams.len() as i64 - 1
    }
    fn write_to_tcp_socket(handle: i64, buf: &[u8]) -> i64 {
        let Some(mut stream) = tcp_stream(handle) else {
            return -1;
        };
        stream.write(buf).map_or(-1, |len| len as i64)
    }
    fn read_from_tcp_socket(handle: i64, buf: &mut [u8]) -> i64 {
        let Some(mut stream) = tcp_stream(handle) else {
            return -1;
        };
        stream.read(buf).map_or(-1, |len| len as i64)
    }
}
