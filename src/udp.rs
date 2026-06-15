extern crate alloc;

use crate::checksum::InternetChecksum;
use crate::ip::IpV4Packet;
use crate::result::Result;
use crate::slice::Sliceable;
use core::fmt;
use core::fmt::Debug;

// https://datatracker.ietf.org/doc/html/rfc2131
// 4.1 Constructing and sending DHCP messages
pub const UDP_PORT_DHCP_SERVER: u16 = 67;
pub const UDP_PORT_DHCP_CLIENT: u16 = 68;

#[repr(packed)]
#[allow(unused)]
#[derive(Copy, Clone, Default)]
pub struct UdpPacket {
    pub ip: IpV4Packet,
    src_port: [u8; 2], // optional
    dst_port: [u8; 2],
    data_size: [u8; 2],
    csum: InternetChecksum,
}
impl UdpPacket {
    pub fn src_port(&self) -> u16 {
        u16::from_be_bytes(self.src_port)
    }
    pub fn dst_port(&self) -> u16 {
        u16::from_be_bytes(self.dst_port)
    }
    pub fn set_src_port(&mut self, port: u16) {
        self.src_port = port.to_be_bytes();
    }
    pub fn set_dst_port(&mut self, port: u16) {
        self.dst_port = port.to_be_bytes();
    }
    pub fn set_data_size(&mut self, data_size: usize) -> Result<()> {
        self.data_size = u16::try_from(data_size)
            .map_err(|_| "udp: data_size does not fit in u16")?
            .to_be_bytes();
        Ok(())
    }
    pub fn data_size(&self) -> usize {
        u16::from_be_bytes(self.data_size) as usize
    }
}
unsafe impl Sliceable for UdpPacket {}
impl Debug for UdpPacket {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "UDP :{} -> :{}", self.src_port(), self.dst_port(),)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::size_of;

    #[test_case]
    fn ports_and_size_are_stored_in_network_byte_order() {
        let mut p = UdpPacket::default();
        p.set_src_port(68);
        p.set_dst_port(0x1234);
        p.set_data_size(0x0148).unwrap();
        // The UDP header comes right after the IPv4 header.
        let udp_header = &p.as_slice()[size_of::<IpV4Packet>()..];
        assert_eq!(udp_header[..6], [0, 68, 0x12, 0x34, 0x01, 0x48]);
        assert_eq!(p.src_port(), 68);
        assert_eq!(p.dst_port(), 0x1234);
        assert_eq!(p.data_size(), 0x0148);
    }

    #[test_case]
    fn set_data_size_refuses_a_size_that_does_not_fit_in_16_bits() {
        let mut p = UdpPacket::default();
        assert_eq!(p.set_data_size(0xFFFF), Ok(()));
        assert!(p.set_data_size(0x1_0000).is_err());
        assert_eq!(p.data_size(), 0xFFFF);
    }
}
