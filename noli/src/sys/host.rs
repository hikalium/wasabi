//! The system calls on the machine that builds the apps. There is no
//! WasabiOS to call there, so the standard library does the work.
//! This is for the unit tests: it has only what they need.
extern crate std;

use crate::sys::api::RawIpV4Addr;
use crate::sys::api::SystemApi;
#[cfg(test)]
use std::cell::RefCell;
use std::net::IpAddr;
use std::net::ToSocketAddrs;
#[cfg(test)]
use std::string::String;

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
}
