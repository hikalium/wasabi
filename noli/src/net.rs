//! The network: how an app finds the address of a host.
extern crate alloc;

use crate::error::Error;
use crate::error::Result;
use crate::sys::api::RawIpV4Addr;
use crate::sys::api::SystemApi;
use crate::sys::Api;
use alloc::vec::Vec;
use core::fmt;

/// An IPv4 address, such as 10.0.2.15.
#[derive(Copy, Clone, Default, PartialEq, Eq)]
pub struct IpV4Addr(RawIpV4Addr);
impl IpV4Addr {
    pub const fn new(bytes: RawIpV4Addr) -> Self {
        Self(bytes)
    }
    pub const fn bytes(&self) -> RawIpV4Addr {
        self.0
    }
}
impl fmt::Display for IpV4Addr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}.{}", self.0[0], self.0[1], self.0[2], self.0[3])
    }
}
impl fmt::Debug for IpV4Addr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Finds the IPv4 addresses of `host`, which is a name such as
/// "example.com" or an address such as "10.0.2.15". One name can have
/// several addresses, so the result is a Vec.
pub fn lookup_host(host: &str) -> Result<Vec<IpV4Addr>> {
    // More addresses than this are left out.
    const MAX_ADDRS: usize = 4;
    let mut addrs = [RawIpV4Addr::default(); MAX_ADDRS];
    let count = Api::nslookup(host, &mut addrs);
    if count < 0 {
        return Err(Error::Failed("lookup_host: no address was found"));
    }
    let addrs = addrs.iter().take(count as usize);
    Ok(addrs.map(|addr| IpV4Addr::new(*addr)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec;

    #[test]
    fn ipv4_addr_is_printed_with_dots() {
        let addr = IpV4Addr::new([10, 0, 2, 15]);
        assert_eq!(addr.bytes(), [10, 0, 2, 15]);
        assert_eq!(format!("{addr}"), "10.0.2.15");
        assert_eq!(format!("{addr:?}"), "10.0.2.15");
    }

    #[test]
    fn lookup_host_takes_an_address_as_it_is() {
        // An address needs no DNS server, so this test does not
        // depend on the network of the machine it runs on.
        let addrs = lookup_host("127.0.0.1");
        assert_eq!(addrs, Ok(vec![IpV4Addr::new([127, 0, 0, 1])]));
        // A host with a space in it is neither an address nor a name.
        assert!(lookup_host("not a host").is_err());
    }
}
