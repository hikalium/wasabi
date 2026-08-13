extern crate alloc;

use crate::arp::ArpPacket;
use crate::dns;
use crate::eth::EthernetAddr;
use crate::executor::sleep;
use crate::fs::find_root_file;
use crate::hpet::global_timestamp;
use crate::icmp;
use crate::ip::parse_ipv4;
use crate::ip::IpV4Addr;
use crate::nic;
use crate::nic::PingPending;
use crate::result::Result;
use crate::slice::Sliceable;
use crate::tcp::TcpSocketState;
use crate::tcp::TCP_CLIENT_SOCKET;
use alloc::vec;
use alloc::vec::Vec;
use core::iter::from_fn;
use core::str;
use core::time::Duration;

/// ICMP echo payload length (bytes) used by [`ping_once_result`].
pub const PING_PAYLOAD_LEN: usize = 32;
const PING_REPLY_TIMEOUT: Duration = Duration::from_millis(1000);

/// Find the MAC address a frame for `dst` has to be sent to. That is
/// `dst` itself when it is on our subnet, and the DHCP-learned default
/// router otherwise: only the link-layer next hop changes, the IP packet
/// still targets `dst`. Prods the network with an ARP request if the next
/// hop is not cached yet, and asks again a few times: a request or its
/// reply can be lost, for example right after the link comes up.
pub async fn next_hop_mac(
    our_mac: EthernetAddr,
    dst: IpV4Addr,
) -> Result<EthernetAddr> {
    const ARP_TRIES: usize = 3;
    const ARP_WAIT: Duration = Duration::from_millis(200);
    let next_hop = nic::next_hop(dst);
    for _ in 0..ARP_TRIES {
        if let Some(mac) = nic::arp_lookup(next_hop) {
            return Ok(mac);
        }
        nic::enqueue_tx_frame(
            ArpPacket::request(our_mac, nic::our_ip(), next_hop)
                .as_slice()
                .to_vec(),
        );
        sleep(ARP_WAIT).await;
    }
    nic::arp_lookup(next_hop).ok_or("ARP unresolved")
}

/// The echo payload ("padding") for one ping: 0xa5 fill with `pad`'s
/// bytes overlaid at the front, truncated to [`PING_PAYLOAD_LEN`].
pub fn ping_payload(pad: &str) -> [u8; PING_PAYLOAD_LEN] {
    let mut payload = [0xa5u8; PING_PAYLOAD_LEN];
    for (d, s) in payload.iter_mut().zip(pad.bytes()) {
        *d = s;
    }
    payload
}

/// Send one ICMP echo request carrying `payload` to `target` and wait
/// for the matching reply.
///
/// Returns `Ok(Some((rtt, src)))` when a reply arrives within the timeout,
/// `Ok(None)` on timeout. An `Err` is only produced for setup failures
/// (NIC not ready yet, or the next hop's MAC could not be resolved). This
/// is the reusable core shared by the `ping` command and the
/// `ping_to_gateway` integration test.
pub async fn ping_once_result(
    target: IpV4Addr,
    seq: u16,
    payload: &[u8; PING_PAYLOAD_LEN],
) -> Result<Option<(Duration, IpV4Addr)>> {
    let our_mac = nic::our_mac().ok_or("NCM not ready (no MAC)")?;
    let dst_mac = next_hop_mac(our_mac, target).await?;

    let id: u16 = 0x1d10;
    let frame = icmp::echo_request_frame(
        our_mac,
        nic::our_ip(),
        dst_mac,
        target,
        id,
        seq,
        payload,
    );
    let sent_at = global_timestamp();
    *nic::PING_PENDING.lock() = Some(PingPending {
        id,
        seq,
        sent_at,
        reply_rtt: None,
        reply_src: None,
    });
    nic::enqueue_tx_frame(frame);

    let deadline = sent_at + PING_REPLY_TIMEOUT;
    loop {
        // Read out under a short-lived guard so the second lock below
        // doesn't deadlock against an `if let` temporary.
        let reply = nic::PING_PENDING
            .lock()
            .as_ref()
            .and_then(|p| Some((p.reply_rtt?, p.reply_src?)));
        if let Some((rtt, src)) = reply {
            *nic::PING_PENDING.lock() = None;
            return Ok(Some((rtt, src)));
        }
        if global_timestamp() >= deadline {
            *nic::PING_PENDING.lock() = None;
            return Ok(None);
        }
        sleep(Duration::from_millis(10)).await;
    }
}

/// The DNS server to ask when the caller has no preference: the one the
/// DHCP lease named, or a public resolver when it named none.
pub fn default_dns_server() -> IpV4Addr {
    // 8.8.8.8 is deliberately off our slirp subnet, so the query has to
    // be routed through the DHCP-learned gateway — which also makes
    // `dns` a handy end-to-end test of that routing.
    const DNS_FALLBACK_SERVER: IpV4Addr = IpV4Addr::new([8, 8, 8, 8]);
    nic::dns_server().unwrap_or(DNS_FALLBACK_SERVER)
}

/// Resolve `hostname` to its IPv4 addresses by asking the DNS server at
/// `server`. Named after the POSIX function that applications call to
/// turn a host name into addresses; ours takes only what it needs.
///
/// Returns an `Err` when the NIC is not ready, the server cannot be
/// reached, no reply arrives in time, or the name has no A record.
pub async fn getaddrinfo(
    hostname: &str,
    server: IpV4Addr,
) -> Result<Vec<IpV4Addr>> {
    const DNS_REPLY_TIMEOUT: Duration = Duration::from_millis(2000);
    let our_mac = nic::our_mac().ok_or("NCM not ready (no MAC)")?;
    if !nic::has_ip() {
        return Err("no IP yet (waiting for DHCP)");
    }
    let server_mac = next_hop_mac(our_mac, server).await?;
    // One query at a time: wait for the ones before us to finish.
    let _turn = dns::wait_for_turn().await;
    let txid = dns::next_transaction_id();
    let query = dns::build_query(
        our_mac,
        nic::our_ip(),
        server_mac,
        server,
        hostname,
        txid,
    )?;
    dns::clear_response();
    nic::enqueue_tx_frame(query);
    let deadline = global_timestamp() + DNS_REPLY_TIMEOUT;
    loop {
        if let Some(frame) = dns::take_response() {
            if let Some((rxid, addrs)) = dns::parse_response(&frame) {
                if rxid == txid {
                    if addrs.is_empty() {
                        return Err("no A records");
                    }
                    return Ok(addrs);
                }
            }
        }
        if global_timestamp() >= deadline {
            return Err("timeout waiting for the DNS reply");
        }
        sleep(Duration::from_millis(10)).await;
    }
}

// What lookup_host() answers about a name in the domain "invalid".
const NO_SUCH_HOST: &str = "No such host: the name ends with .invalid";

/// Whether `name` is "invalid" or ends with ".invalid": RFC 6761
/// (6.4) keeps these names as ones that never exist. Capital letters,
/// and a dot at the end, do not make it another name.
fn is_invalid_name(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    let last = name.rsplit('.').next().unwrap_or(name);
    last.eq_ignore_ascii_case("invalid")
}

/// Find `host` in `hosts`, the text of a hosts file. A line of it has
/// an address and then the names of the host at that address, with
/// spaces between them, as in /etc/hosts of Unix. What follows a # is
/// a comment. Names are compared without telling capital letters
/// from small ones, as DNS does.
fn lookup_hosts_file(hosts: &str, host: &str) -> Option<IpV4Addr> {
    for line in hosts.lines() {
        let line = line.split('#').next().unwrap_or_default();
        let mut words = line.split_whitespace();
        let Some(Ok(addr)) = words.next().map(parse_ipv4) else {
            continue;
        };
        if words.any(|name| name.eq_ignore_ascii_case(host)) {
            return Some(addr);
        }
    }
    None
}

/// Find the IPv4 addresses of `host`, which is either an address such
/// as "10.0.2.15" or a name. A name is looked for in the hosts file
/// of the boot volume first, and the default DNS server is asked
/// about it when it is not there. This is what a program does with
/// the host part of a URL before it connects. The result has one
/// address or more.
pub async fn lookup_host(host: &str) -> Result<Vec<IpV4Addr>> {
    // scripts/launch_qemu.sh puts default/hosts.txt in the root
    // directory of the boot volume.
    const HOSTS_FILE_NAME: &str = "hosts.txt";
    if let Ok(addr) = parse_ipv4(host) {
        return Ok(vec![addr]);
    }
    // RFC 6761 (6.4) tells a resolver to answer at once that such a
    // name does not exist, without asking a DNS server.
    if is_invalid_name(host) {
        return Err(NO_SUCH_HOST);
    }
    let hosts = find_root_file(HOSTS_FILE_NAME);
    let hosts = hosts.and_then(|file| str::from_utf8(file.data()).ok());
    if let Some(addr) = hosts.and_then(|hosts| lookup_hosts_file(hosts, host)) {
        return Ok(vec![addr]);
    }
    getaddrinfo(host, default_dns_server()).await
}

// How long tcp_connect(), tcp_write() and tcp_read() wait for the peer
// before they give up.
const TCP_TIMEOUT: Duration = Duration::from_secs(10);

/// Open a TCP connection from the client socket to `port` of `addr`,
/// and return once it is established. The socket carries one
/// connection at a time, so this fails while another one is open.
pub async fn tcp_connect(addr: IpV4Addr, port: u16) -> Result<()> {
    let sock = &TCP_CLIENT_SOCKET;
    let our_mac = nic::our_mac().ok_or("NCM not ready (no MAC)")?;
    if !nic::has_ip() {
        return Err("no IP yet (waiting for DHCP)");
    }
    let peer_mac = next_hop_mac(our_mac, addr).await?;
    let syn = sock.connect(
        our_mac,
        nic::our_ip(),
        peer_mac,
        addr,
        port,
        global_timestamp(),
    )?;
    nic::enqueue_tx_frame(syn);
    let deadline = global_timestamp() + TCP_TIMEOUT;
    while sock.state() == TcpSocketState::SynSent {
        if global_timestamp() >= deadline {
            sock.abort();
            return Err("TCP: timeout while connecting");
        }
        sleep(Duration::from_millis(10)).await;
    }
    if sock.state() != TcpSocketState::Established {
        return Err("TCP: the peer refused the connection");
    }
    Ok(())
}

// What tcp_write() and tcp_read() answer when the peer has ended the
// connection with a RST: RFC 9293 (3.10.7.4) tells a TCP to answer
// the senders and the receivers that wait with "reset".
const RESET_BY_PEER: &str = "TCP: the peer reset the connection";
// And when the socket has given the connection up because the peer
// stayed silent: RFC 9293 (3.10.8) tells a TCP to answer the calls
// that wait with an error after such a timeout.
const TIMED_OUT: &str = "TCP: the peer stopped answering";

/// Send `data` over the connection of the client socket. Returns its
/// length once the peer has acknowledged every byte, or has closed
/// the connection. Until then the bytes are in the socket, and
/// would be lost if the caller gave up the connection right away.
/// Fails when the peer has reset the connection or has stopped
/// answering.
pub async fn tcp_write(data: &[u8]) -> Result<usize> {
    let sock = &TCP_CLIENT_SOCKET;
    if sock.was_reset_by_peer() {
        return Err(RESET_BY_PEER);
    }
    if sock.was_timed_out() {
        return Err(TIMED_OUT);
    }
    if sock.state() != TcpSocketState::Established {
        return Err("TCP: not connected");
    }
    sock.push_tx_bytes(data);
    let deadline = global_timestamp() + TCP_TIMEOUT;
    while sock.state() == TcpSocketState::Established && sock.tx_pending() > 0 {
        if global_timestamp() >= deadline {
            sock.abort();
            return Err("TCP: timeout while sending");
        }
        sleep(Duration::from_millis(10)).await;
    }
    if sock.was_reset_by_peer() {
        // The RST came while the bytes were waiting for their ACK.
        return Err(RESET_BY_PEER);
    }
    if sock.was_timed_out() {
        // The ACK did not come, and nothing else either.
        return Err(TIMED_OUT);
    }
    Ok(data.len())
}

/// Move the bytes that have arrived on the connection of the client
/// socket into `buf`, and return how many they are. Waits when there
/// is none yet. Returns 0 when the peer has closed the connection
/// and every byte has been taken, which is how the end of the data
/// is told. Fails when the peer has reset the connection or has
/// stopped answering: the bytes that have arrived may not be all
/// that the peer had to send.
pub async fn tcp_read(buf: &mut [u8]) -> Result<usize> {
    let sock = &TCP_CLIENT_SOCKET;
    let deadline = global_timestamp() + TCP_TIMEOUT;
    loop {
        if sock.was_reset_by_peer() {
            return Err(RESET_BY_PEER);
        }
        if sock.was_timed_out() {
            return Err(TIMED_OUT);
        }
        // Look at the state before taking the bytes: once the socket
        // is Closed nothing more arrives, so the bytes taken after
        // that are all the rest.
        let ended = sock.state() == TcpSocketState::Closed;
        let mut len = 0;
        for (dst, byte) in buf.iter_mut().zip(from_fn(|| sock.pop_rx_byte())) {
            *dst = byte;
            len += 1;
        }
        if len > 0 || ended || buf.is_empty() {
            return Ok(len);
        }
        if global_timestamp() >= deadline {
            sock.abort();
            return Err("TCP: timeout while waiting for data");
        }
        sleep(Duration::from_millis(10)).await;
    }
}

/// Give up the connection of the client socket, if there is one, so
/// that the next tcp_connect() can start.
pub fn tcp_abort() {
    let sock = &TCP_CLIENT_SOCKET;
    // A socket that is Closed has no connection to give up: abort()
    // would only make it skip a local port.
    if sock.state() != TcpSocketState::Closed {
        sock.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::block_on_with_tasks;
    use crate::executor::block_on;
    use crate::tcp::TcpPacket;
    use crate::tcp::TcpSocket;
    use core::mem::size_of;

    const OUR_MAC: EthernetAddr =
        EthernetAddr::new([0x52, 0x54, 0, 0x12, 0x34, 0x56]);

    #[test_case]
    fn next_hop_mac_is_the_address_of_the_router_for_a_far_host() {
        let router = IpV4Addr::new([10, 0, 2, 2]);
        let router_mac = EthernetAddr::new([0x52, 0x55, 10, 0, 2, 2]);
        nic::set_our_ip(IpV4Addr::new([10, 0, 2, 15]));
        *nic::NETMASK.lock() = Some(IpV4Addr::new([255, 255, 255, 0]));
        *nic::ROUTER.lock() = Some(router);
        nic::learn_arp(router, router_mac);
        // 8.8.8.8 is not on our subnet, and nobody has told us its MAC
        // address: the frame for it goes to the router.
        let far_host = IpV4Addr::new([8, 8, 8, 8]);
        let mac = block_on(next_hop_mac(OUR_MAC, far_host));
        assert_eq!(mac, Ok(router_mac));
        nic::set_our_ip(IpV4Addr::new([0, 0, 0, 0]));
        *nic::NETMASK.lock() = None;
        *nic::ROUTER.lock() = None;
        nic::ARP_CACHE.lock().clear();
    }

    #[test_case]
    fn default_dns_server_is_the_one_of_the_lease_if_it_named_one() {
        assert_eq!(default_dns_server(), IpV4Addr::new([8, 8, 8, 8]));
        *nic::DNS_SERVER.lock() = Some(IpV4Addr::new([10, 0, 2, 3]));
        assert_eq!(default_dns_server(), IpV4Addr::new([10, 0, 2, 3]));
        *nic::DNS_SERVER.lock() = None;
    }

    #[test_case]
    fn getaddrinfo_fails_while_the_nic_is_not_ready() {
        let server = IpV4Addr::new([10, 0, 2, 3]);
        let addrs = block_on(getaddrinfo("example.com", server));
        assert_eq!(addrs, Err("NCM not ready (no MAC)"));
        *nic::OUR_MAC.lock() = Some(OUR_MAC);
        let addrs = block_on(getaddrinfo("example.com", server));
        assert_eq!(addrs, Err("no IP yet (waiting for DHCP)"));
        *nic::OUR_MAC.lock() = None;
    }

    #[test_case]
    fn lookup_host_takes_an_address_as_it_is() {
        // No DNS server is asked, so this works without a network.
        let addrs = block_on_with_tasks(lookup_host("10.0.2.100"));
        assert_eq!(addrs, Ok(vec![IpV4Addr::new([10, 0, 2, 100])]));
        // What is not an address is taken as a name. There is no NIC
        // in the unit tests to ask about it.
        assert!(block_on_with_tasks(lookup_host("10.0.2")).is_err());
        assert!(block_on_with_tasks(lookup_host("example.com")).is_err());
    }
    #[test_case]
    fn lookup_host_does_not_ask_about_a_name_that_ends_with_invalid() {
        for name in ["invalid", "wasabi.invalid", "Wasabi.INVALID."] {
            assert!(is_invalid_name(name), "{name}");
            let addrs = block_on_with_tasks(lookup_host(name));
            assert_eq!(addrs, Err(NO_SUCH_HOST), "{name}");
        }
        // These go to the DNS server, so the error is another one:
        // there is no NIC to ask through.
        for name in ["invalid.example", "notinvalid", "wasabi.invalid.com"] {
            assert!(!is_invalid_name(name), "{name}");
            let addrs = block_on_with_tasks(lookup_host(name));
            assert!(addrs.is_err_and(|e| e != NO_SUCH_HOST), "{name}");
        }
    }
    #[test_case]
    fn lookup_hosts_file_finds_the_address_of_a_name() {
        let hosts = "# A comment\n\
                     10.0.2.2 host.test gateway.test # The host\n\
                     \n\
                     not.an.address broken.test\n\
                     10.0.2.3\tdns.test\n\
                     10.0.2.4 host.test\n";
        let addr = |last| Some(IpV4Addr::new([10, 0, 2, last]));
        // The first line that has the name is taken.
        assert_eq!(lookup_hosts_file(hosts, "host.test"), addr(2));
        assert_eq!(lookup_hosts_file(hosts, "gateway.test"), addr(2));
        assert_eq!(lookup_hosts_file(hosts, "DNS.Test"), addr(3));
        for name in ["test", "host.tes", "broken.test", "10.0.2.2", "The"] {
            assert_eq!(lookup_hosts_file(hosts, name), None, "{name}");
        }
        assert_eq!(lookup_hosts_file("", "host.test"), None);
    }
    #[test_case]
    fn lookup_host_finds_host_test_in_the_hosts_file() {
        // default/hosts.txt gives host.test the address of the
        // machine that runs QEMU. No DNS server is asked about it,
        // so this works without a network.
        let addrs = block_on_with_tasks(lookup_host("host.test"));
        assert_eq!(addrs, Ok(vec![IpV4Addr::new([10, 0, 2, 2])]));
        // A name that is not in the file still goes to the DNS
        // server, which the unit tests have no NIC to reach.
        assert!(block_on_with_tasks(lookup_host("nohost.test")).is_err());
    }
    #[test_case]
    fn tcp_functions_tell_that_there_is_no_connection() {
        // There is no NIC in the unit tests to connect through.
        let addr = IpV4Addr::new([10, 0, 2, 100]);
        assert!(block_on_with_tasks(tcp_connect(addr, 80)).is_err());
        assert!(block_on_with_tasks(tcp_write(b"hello")).is_err());
        // Nothing has arrived and nothing will: this is the end of
        // the data, not a reason to wait.
        let mut buf = [0u8; 4];
        assert_eq!(block_on_with_tasks(tcp_read(&mut buf)), Ok(0));
        tcp_abort();
        assert_eq!(TCP_CLIENT_SOCKET.state(), TcpSocketState::Closed);
    }
    #[test_case]
    fn tcp_abort_without_a_connection_does_not_skip_a_local_port() {
        const NOW: Duration = Duration::ZERO;
        let client = &TCP_CLIENT_SOCKET;
        let mac = EthernetAddr::zero();
        let ip = IpV4Addr::new([127, 0, 0, 1]);
        // The source port of a SYN is the local port of its connection.
        let connect = || {
            let syn = client.connect(mac, ip, mac, ip, 80, NOW).unwrap();
            TcpPacket::copy_from_slice(&syn).unwrap().src_port()
        };
        tcp_abort();
        let first = connect();
        // Giving up the connection moves the socket to the next port.
        // After that there is nothing to give up.
        tcp_abort();
        tcp_abort();
        assert_eq!(connect(), first + 1);
        tcp_abort();
    }
    #[test_case]
    fn tcp_read_and_tcp_write_fail_when_the_peer_resets_the_connection() {
        const PORT: u16 = 80;
        const NOW: Duration = Duration::ZERO;
        let client = &TCP_CLIENT_SOCKET;
        let server = TcpSocket::new_server(PORT);
        let mac = EthernetAddr::zero();
        let ip = IpV4Addr::new([127, 0, 0, 1]);
        // Pass the frames of the handshake between the two sockets.
        tcp_abort();
        let syn = client.connect(mac, ip, mac, ip, PORT, NOW).unwrap();
        let syn_ack = server.handle_rx(&syn, mac, ip, NOW).unwrap();
        let ack = client.handle_rx(&syn_ack, mac, ip, NOW).unwrap();
        assert!(server.handle_rx(&ack, mac, ip, NOW).is_none());
        // A part of the data of the server arrives.
        server.push_tx_bytes(b"hel");
        let data = server.poll_tx(mac, ip, NOW).unwrap();
        client.handle_rx(&data, mac, ip, NOW);
        // What comes next is not the rest but a RST: here, the same
        // segment with the RST flag.
        let mut tcp = TcpPacket::copy_from_slice(&data).unwrap();
        tcp.set_rst();
        let mut rst = data.clone();
        rst[..size_of::<TcpPacket>()].copy_from_slice(tcp.as_slice());
        client.handle_rx(&rst, mac, ip, NOW);
        assert_eq!(client.state(), TcpSocketState::Closed);
        let written = block_on_with_tasks(tcp_write(b"hello"));
        assert_eq!(written, Err(RESET_BY_PEER));
        // "hel" is not handed over as if it were all the data.
        let mut buf = [0u8; 8];
        let read = block_on_with_tasks(tcp_read(&mut buf));
        assert_eq!(read, Err(RESET_BY_PEER));
        // The next connection starts without the reset of this one.
        let syn = client.connect(mac, ip, mac, ip, PORT, NOW);
        assert!(syn.is_ok() && !client.was_reset_by_peer());
        tcp_abort();
    }
    #[test_case]
    fn tcp_read_and_tcp_write_fail_when_the_peer_stops_answering() {
        const PORT: u16 = 80;
        const NOW: Duration = Duration::ZERO;
        let client = &TCP_CLIENT_SOCKET;
        let server = TcpSocket::new_server(PORT);
        let mac = EthernetAddr::zero();
        let ip = IpV4Addr::new([127, 0, 0, 1]);
        tcp_abort();
        let syn = client.connect(mac, ip, mac, ip, PORT, NOW).unwrap();
        let syn_ack = server.handle_rx(&syn, mac, ip, NOW).unwrap();
        let ack = client.handle_rx(&syn_ack, mac, ip, NOW).unwrap();
        assert!(server.handle_rx(&ack, mac, ip, NOW).is_none());
        // A part of the data of the server arrives, and then nothing
        // more: no data, no FIN, and no answer to the keepalive probes
        // of the next minute. The socket gives the connection up.
        server.push_tx_bytes(b"hel");
        let data = server.poll_tx(mac, ip, NOW).unwrap();
        client.handle_rx(&data, mac, ip, NOW);
        for second in 1..=60 {
            client.poll_tx(mac, ip, Duration::from_secs(second));
        }
        assert_eq!(client.state(), TcpSocketState::Closed);
        let written = block_on_with_tasks(tcp_write(b"hello"));
        assert_eq!(written, Err(TIMED_OUT));
        // "hel" is not handed over as if it were all the data.
        let mut buf = [0u8; 8];
        let read = block_on_with_tasks(tcp_read(&mut buf));
        assert_eq!(read, Err(TIMED_OUT));
        // The next connection starts without the timeout of this one.
        let syn = client.connect(mac, ip, mac, ip, PORT, NOW);
        assert!(syn.is_ok() && !client.was_timed_out());
        tcp_abort();
    }
}
