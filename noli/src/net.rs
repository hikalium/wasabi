//! The network: how an app finds the address of a host and talks to
//! it over TCP.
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

/// Where to connect to: an address and a port.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct SocketAddr {
    addr: IpV4Addr,
    port: u16,
}
impl SocketAddr {
    pub fn addr(&self) -> IpV4Addr {
        self.addr
    }
    pub fn port(&self) -> u16 {
        self.port
    }
}
impl From<(IpV4Addr, u16)> for SocketAddr {
    fn from((addr, port): (IpV4Addr, u16)) -> Self {
        Self { addr, port }
    }
}

/// A TCP connection: bytes written at one end can be read at the
/// other end in the same order.
#[derive(Debug)]
pub struct TcpStream {
    sock_addr: SocketAddr,
    handle: i64,
}
impl TcpStream {
    /// Opens a connection to `sock_addr`. WasabiOS keeps one
    /// connection at a time for an app, so this gives up the
    /// connection that was opened before.
    pub fn connect(sock_addr: SocketAddr) -> Result<Self> {
        let handle =
            Api::open_tcp_socket(sock_addr.addr.bytes(), sock_addr.port);
        if handle < 0 {
            return Err(Error::Failed("TcpStream: failed to connect"));
        }
        Ok(Self { sock_addr, handle })
    }
    /// Where this stream is connected to.
    pub fn sock_addr(&self) -> &SocketAddr {
        &self.sock_addr
    }
    /// Sends `buf` to the peer, and returns how many bytes were sent.
    pub fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let len = Api::write_to_tcp_socket(self.handle, buf);
        if len < 0 {
            return Err(Error::Failed("TcpStream: failed to write"));
        }
        Ok(len as usize)
    }
    /// Reads what the peer has sent into `buf`, and returns how many
    /// bytes were read. Waits until there is a byte to read. Returns
    /// 0 when the peer has closed the connection and nothing is left
    /// to read.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let len = Api::read_from_tcp_socket(self.handle, buf);
        if len < 0 {
            return Err(Error::Failed("TcpStream: failed to read"));
        }
        Ok(len as usize)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use alloc::format;
    use alloc::vec;
    use std::io::Read;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;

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
    #[test]
    fn socket_addr_is_made_from_an_address_and_a_port() {
        let addr = IpV4Addr::new([10, 0, 2, 100]);
        let sock_addr: SocketAddr = (addr, 80).into();
        assert_eq!((sock_addr.addr(), sock_addr.port()), (addr, 80));
    }

    #[test]
    fn tcp_stream_writes_and_reads_until_the_peer_closes() {
        // A server on this machine, on a port that the OS has picked:
        // it sends back what it has read in capital letters, and
        // closes the connection.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 5];
            stream.read_exact(&mut request).unwrap();
            stream.write_all(&request.to_ascii_uppercase()).unwrap();
        });
        let localhost = IpV4Addr::new([127, 0, 0, 1]);
        let mut stream = TcpStream::connect((localhost, port).into()).unwrap();
        assert_eq!(stream.sock_addr().port(), port);
        assert_eq!(stream.write(b"hello"), Ok(5));
        // The answer may arrive in pieces, so read up to the end.
        let mut answer = Vec::new();
        let mut buf = [0u8; 4];
        loop {
            match stream.read(&mut buf).unwrap() {
                0 => break,
                len => answer.extend_from_slice(&buf[..len]),
            }
        }
        assert_eq!(answer, b"HELLO");
        server.join().unwrap();
        // Nothing listens on the port any more.
        assert!(TcpStream::connect((localhost, port).into()).is_err());
    }

    #[test]
    fn tcp_stream_fails_with_a_handle_that_is_not_open() {
        let sock_addr = (IpV4Addr::new([127, 0, 0, 1]), 80).into();
        let mut stream = TcpStream {
            sock_addr,
            handle: i64::MAX,
        };
        assert!(stream.write(b"hello").is_err());
        assert!(stream.read(&mut [0u8; 4]).is_err());
    }
}
