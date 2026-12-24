extern crate alloc;

use crate::arp::ArpPacket;
use crate::dns;
use crate::eth::EthernetAddr;
use crate::executor::sleep;
use crate::hpet::global_timestamp;
use crate::icmp;
use crate::ip::parse_ipv4;
use crate::ip::IpV4Addr;
use crate::nic;
use crate::nic::PingPending;
use crate::result::Result;
use crate::slice::Sliceable;
use alloc::vec;
use alloc::vec::Vec;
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

/// Send one ICMP echo request to `target` and wait for the matching reply.
///
/// Returns `Ok(Some((rtt, src)))` when a reply arrives within the timeout,
/// `Ok(None)` on timeout. An `Err` is only produced for setup failures
/// (NIC not ready yet, or the next hop's MAC could not be resolved). This
/// is the reusable core shared by the `ping` command and the
/// `ping_to_gateway` integration test.
pub async fn ping_once_result(
    target: IpV4Addr,
    seq: u16,
) -> Result<Option<(Duration, IpV4Addr)>> {
    let our_mac = nic::our_mac().ok_or("NCM not ready (no MAC)")?;
    let dst_mac = next_hop_mac(our_mac, target).await?;

    let id: u16 = 0x1d10;
    let payload = [0xa5u8; PING_PAYLOAD_LEN];
    let frame = icmp::echo_request_frame(
        our_mac,
        nic::our_ip(),
        dst_mac,
        target,
        id,
        seq,
        &payload,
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

/// Find the IPv4 addresses of `host`, which is either an address such
/// as "10.0.2.15" or a name to ask the default DNS server about. This
/// is what a program does with the host part of a URL before it
/// connects. The result has one address or more.
pub async fn lookup_host(host: &str) -> Result<Vec<IpV4Addr>> {
    if let Ok(addr) = parse_ipv4(host) {
        return Ok(vec![addr]);
    }
    // RFC 6761 (6.4) tells a resolver to answer at once that such a
    // name does not exist, without asking a DNS server.
    if is_invalid_name(host) {
        return Err(NO_SUCH_HOST);
    }
    getaddrinfo(host, default_dns_server()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::block_on_with_tasks;
    use crate::executor::block_on;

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
}
