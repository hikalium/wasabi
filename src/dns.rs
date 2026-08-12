extern crate alloc;

use crate::eth::EthernetAddr;
use crate::eth::EthernetHeader;
use crate::eth::EthernetType;
use crate::executor::sleep;
use crate::ip::IpV4Addr;
use crate::ip::IpV4Packet;
use crate::ip::IpV4Protocol;
use crate::mutex::Mutex;
use crate::mutex::MutexGuard;
use crate::result::Result;
use crate::slice::Sliceable;
use crate::udp::UdpPacket;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::mem::size_of;
use core::sync::atomic::AtomicU16;
use core::sync::atomic::Ordering;
use core::time::Duration;

pub const PORT_DNS: u16 = 53;
// Fixed ephemeral source port for our queries. One query is outstanding
// at a time, so a single port is enough.
const DNS_SRC_PORT: u16 = 50000;

// A DNS message header (RFC 1035 §4.1.1) preceded by the lower-layer
// headers, so the whole query serialises as one Ethernet frame the same
// way `DhcpPacket` does.
#[repr(packed)]
#[allow(unused)]
#[derive(Copy, Clone, Default)]
struct DnsHeader {
    udp: UdpPacket,
    transaction_id: [u8; 2],
    flags: [u8; 2],
    num_questions: [u8; 2],
    num_answers: [u8; 2],
    num_authority_rr: [u8; 2],
    num_additional_rr: [u8; 2],
}
const _: () = assert!(size_of::<DnsHeader>() - size_of::<UdpPacket>() == 12);
unsafe impl Sliceable for DnsHeader {}

// DNS reply frames stashed by the NCM rx path for the waiting `dns`
// command to pick up. A queue rather than a single slot because several
// queries can be outstanding at once, and their replies would otherwise
// overwrite each other before anyone looked.
static DNS_RX: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
// A burst is not bounded any more, so this is the one place replies can
// still be lost: it has to hold whatever arrives between two passes of
// the waiting command. Matched to the tx queue depth, since that is
// what bounds how many can be in flight.
const DNS_RX_MAX: usize = 256;

/// Called from the NCM rx path for any UDP frame whose source port is
/// 53. Stores the raw frame so a pending query can parse it.
pub fn deliver_response(frame: &[u8]) {
    let mut rx = DNS_RX.lock();
    if rx.len() >= DNS_RX_MAX {
        rx.pop_front();
    }
    rx.push_back(frame.to_vec());
}

/// Drop any stale replies before sending a new query.
pub fn clear_response() {
    DNS_RX.lock().clear();
}

/// Take the oldest stored reply frame, if one has arrived.
pub fn take_response() -> Option<Vec<u8>> {
    DNS_RX.lock().pop_front()
}

// A reply comes back to one port and is kept in one place (`DNS_RX`),
// so only one query can be outstanding at a time. A task holds this
// lock from before it sends a query until it is done with the reply.
static DNS_TURN: Mutex<()> = Mutex::new(());

/// Wait until no other query is outstanding. The turn of the caller ends
/// when the returned guard is dropped.
pub async fn wait_for_turn() -> MutexGuard<'static, ()> {
    loop {
        if let Ok(turn) = DNS_TURN.try_lock() {
            return turn;
        }
        sleep(Duration::from_millis(10)).await;
    }
}

// The ID of the next query (RFC 1035 4.1.1). A server copies the ID of a
// query into its reply. Each query gets an ID of its own, so that a late
// reply to a query we gave up on is not taken for the reply to the next.
static NEXT_TRANSACTION_ID: AtomicU16 = AtomicU16::new(0x4321);

pub fn next_transaction_id() -> u16 {
    NEXT_TRANSACTION_ID.fetch_add(1, Ordering::Relaxed)
}

/// Build a DNS A-record query for `hostname` as a complete Ethernet
/// frame. The frame is addressed at layer 2 to `next_hop_mac` (the
/// gateway when `server` is off-subnet) but carries `server` as the IP
/// destination, so it rides out through the router unchanged.
pub fn build_query(
    our_mac: EthernetAddr,
    our_ip: IpV4Addr,
    next_hop_mac: EthernetAddr,
    server: IpV4Addr,
    hostname: &str,
    txid: u16,
) -> Result<Vec<u8>> {
    // Question section: length-prefixed labels, a root label (0), then
    // QTYPE=A(1) and QCLASS=IN(1).
    let mut question = Vec::new();
    for label in hostname.trim().split('.') {
        if label.is_empty() {
            continue;
        }
        let b = label.as_bytes();
        if b.len() > 63 {
            return Err("dns: label too long");
        }
        question.push(b.len() as u8);
        question.extend_from_slice(b);
    }
    question.push(0);
    question.extend_from_slice(&[0, 1, 0, 1]);

    // Bytes after the IP header = UDP header (8) + DNS header (12) +
    // question. This is both the IP payload length and the UDP length.
    let udp_payload_len = 12 + question.len();
    let after_ip =
        (size_of::<UdpPacket>() - size_of::<IpV4Packet>()) + udp_payload_len;

    let eth = EthernetHeader::new(next_hop_mac, our_mac, EthernetType::ip_v4());
    let ip =
        IpV4Packet::new(eth, server, our_ip, IpV4Protocol::udp(), after_ip);

    let mut hdr = DnsHeader::default();
    hdr.udp.ip = ip;
    hdr.udp.set_src_port(DNS_SRC_PORT);
    hdr.udp.set_dst_port(PORT_DNS);
    hdr.udp.set_data_size(after_ip)?;
    hdr.transaction_id = txid.to_be_bytes();
    // A standard query with two flags set:
    // 0x0100 = RD (recursion desired), 0x0020 = AD (authentic data).
    hdr.flags = [0x01, 0x20];
    hdr.num_questions = [0x00, 0x01];
    hdr.udp.ip.recompute_checksum();

    let mut frame = Vec::with_capacity(size_of::<DnsHeader>() + question.len());
    frame.extend_from_slice(hdr.as_slice());
    frame.extend_from_slice(&question);
    Ok(frame)
}

/// Parse a DNS response frame, returning its transaction id and every
/// IPv4 address found in an A record. Returns `None` if the frame is too
/// short or malformed.
pub fn parse_response(frame: &[u8]) -> Option<(u16, Vec<IpV4Addr>)> {
    let base = size_of::<DnsHeader>();
    if frame.len() < base {
        return None;
    }
    let hdr = DnsHeader::copy_from_slice(&frame[..base]).ok()?;
    let txid = u16::from_be_bytes(hdr.transaction_id);
    let num_q = u16::from_be_bytes(hdr.num_questions) as usize;
    let num_a = u16::from_be_bytes(hdr.num_answers) as usize;

    // The DNS message body (question + answers) follows the fixed
    // header, which `DnsHeader` already spans.
    let mut i = base;
    for _ in 0..num_q {
        i = skip_name(frame, i)?;
        i = i.checked_add(4)?; // QTYPE + QCLASS
    }
    let mut addrs = Vec::new();
    for _ in 0..num_a {
        i = skip_name(frame, i)?;
        // TYPE(2) CLASS(2) TTL(4) RDLENGTH(2) then RDATA.
        if i + 10 > frame.len() {
            break;
        }
        let rtype = u16::from_be_bytes([frame[i], frame[i + 1]]);
        let rdlen = u16::from_be_bytes([frame[i + 8], frame[i + 9]]) as usize;
        i += 10;
        if i + rdlen > frame.len() {
            break;
        }
        if rtype == 1 && rdlen == 4 {
            addrs.push(IpV4Addr::new([
                frame[i],
                frame[i + 1],
                frame[i + 2],
                frame[i + 3],
            ]));
        }
        i += rdlen;
    }
    Some((txid, addrs))
}

// Advance past a DNS name starting at `i`: a run of length-prefixed
// labels ended by a 0 byte, or a 2-byte compression pointer (top two
// bits of the length set, RFC 1035 §4.1.4).
fn skip_name(frame: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let len = *frame.get(i)?;
        if len & 0xc0 == 0xc0 {
            return Some(i + 2);
        }
        if len == 0 {
            return Some(i + 1);
        }
        i = i.checked_add(1 + len as usize)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUR_MAC: EthernetAddr =
        EthernetAddr::new([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
    const GATEWAY_MAC: EthernetAddr =
        EthernetAddr::new([0x52, 0x55, 10, 0, 2, 2]);
    const OUR_IP: IpV4Addr = IpV4Addr::new([10, 0, 2, 15]);
    const SERVER: IpV4Addr = IpV4Addr::new([8, 8, 8, 8]);
    // The DNS message starts after the Ethernet, IPv4 and UDP headers.
    const MESSAGE: usize = size_of::<UdpPacket>();

    fn query(hostname: &str) -> Result<Vec<u8>> {
        build_query(OUR_MAC, OUR_IP, GATEWAY_MAC, SERVER, hostname, 0x4321)
    }

    #[test_case]
    fn build_query_asks_for_the_a_record_of_the_name() {
        let frame = query("github.com").unwrap();
        let udp = UdpPacket::copy_from_slice(&frame[..MESSAGE]).unwrap();
        // To the server's address, by way of the gateway.
        assert!(udp.ip.eth.dst() == GATEWAY_MAC);
        assert!(udp.ip.dst() == SERVER);
        assert_eq!(udp.dst_port(), PORT_DNS);
        // The UDP length covers the UDP header (8 bytes) and the message.
        assert_eq!(udp.data_size(), 8 + frame.len() - MESSAGE);
        assert_eq!(
            frame[MESSAGE..],
            [
                0x43, 0x21, // ID
                0x01, 0x20, // flags: RD and AD
                0, 1, 0, 0, 0, 0, 0, 0, // one question and nothing else
                6, b'g', b'i', b't', b'h', b'u', b'b', // "github"
                3, b'c', b'o', b'm', // "com"
                0,    // the root: the end of the name
                0, 1, // QTYPE: A
                0, 1, // QCLASS: IN
            ]
        );
    }

    #[test_case]
    fn build_query_refuses_a_label_longer_than_63_bytes() {
        let label = [b'a'; 64];
        let longest = core::str::from_utf8(&label[..63]).unwrap();
        assert!(query(longest).is_ok());
        let too_long = core::str::from_utf8(&label).unwrap();
        assert!(query(too_long).is_err());
    }

    // A reply to query("github.com"): the query, marked as a response,
    // with `count` in the answer count and `answers` after the question.
    fn reply(count: u16, answers: &[u8]) -> Vec<u8> {
        let mut frame = query("github.com").unwrap();
        frame[MESSAGE + 2] = 0x81; // QR (response) and RD
        frame[MESSAGE + 3] = 0x80; // RA
        frame[MESSAGE + 6..MESSAGE + 8].copy_from_slice(&count.to_be_bytes());
        frame.extend_from_slice(answers);
        frame
    }

    // An A record. Its name is a pointer to offset 12 of the message,
    // where the name in the question is.
    const A_RECORD: [u8; 16] = [
        0xc0, 0x0c, // NAME
        0, 1, // TYPE: A
        0, 1, // CLASS: IN
        0, 0, 0, 60, // TTL
        0, 4, // RDLENGTH
        140, 82, 114, 3, // RDATA
    ];

    #[test_case]
    fn parse_response_returns_the_id_and_the_addresses() {
        // A CNAME record comes first. Its RDATA is a name ("www" and a
        // pointer), not an address.
        let mut answers = Vec::new();
        answers.extend_from_slice(&[0xc0, 0x0c, 0, 5, 0, 1, 0, 0, 0, 60, 0, 6]);
        answers.extend_from_slice(&[3, b'w', b'w', b'w', 0xc0, 0x0c]);
        answers.extend_from_slice(&A_RECORD);
        let (id, addrs) = parse_response(&reply(2, &answers)).unwrap();
        assert_eq!(id, 0x4321);
        assert!(addrs == [IpV4Addr::new([140, 82, 114, 3])]);
    }

    #[test_case]
    fn parse_response_without_an_answer_returns_no_address() {
        let (id, addrs) = parse_response(&reply(0, &[])).unwrap();
        assert_eq!(id, 0x4321);
        assert!(addrs.is_empty());
    }

    #[test_case]
    fn parse_response_does_not_read_past_the_end_of_the_frame() {
        // The header counts two answers, but the second one is cut short.
        let mut answers = Vec::new();
        answers.extend_from_slice(&A_RECORD);
        answers.extend_from_slice(&A_RECORD[..5]);
        let (_, addrs) = parse_response(&reply(2, &answers)).unwrap();
        assert_eq!(addrs.len(), 1);
        // RDLENGTH is larger than what is left of the frame.
        let mut record = A_RECORD;
        record[11] = 200;
        let (_, addrs) = parse_response(&reply(1, &record)).unwrap();
        assert!(addrs.is_empty());
        // A label of a name runs past the end of the frame.
        assert!(parse_response(&reply(1, &[5, b'a'])).is_none());
        // The frame ends in the middle of the header.
        assert!(parse_response(&reply(0, &[])[..MESSAGE + 5]).is_none());
    }

    #[test_case]
    fn next_transaction_id_is_new_each_time() {
        let first = next_transaction_id();
        assert_eq!(next_transaction_id(), first.wrapping_add(1));
    }
}
