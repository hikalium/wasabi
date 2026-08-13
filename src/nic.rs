extern crate alloc;

use crate::arp::ArpPacket;
use crate::dhcp::DhcpPacket;
use crate::dhcp::DHCP_OPT_DNS;
use crate::dhcp::DHCP_OPT_MESSAGE_TYPE;
use crate::dhcp::DHCP_OPT_MESSAGE_TYPE_ACK;
use crate::dhcp::DHCP_OPT_MESSAGE_TYPE_END;
use crate::dhcp::DHCP_OPT_MESSAGE_TYPE_OFFER;
use crate::dhcp::DHCP_OPT_MESSAGE_TYPE_PADDING;
use crate::dhcp::DHCP_OPT_NETMASK;
use crate::dhcp::DHCP_OPT_ROUTER;
use crate::dhcp::DHCP_OPT_SERVER_ID;
use crate::eth::EthernetAddr;
use crate::executor::sleep;
use crate::executor::spawn_global;
use crate::executor::with_timeout;
use crate::executor::yield_execution;
use crate::icmp;
use crate::icmp::IcmpPacket;
use crate::info;
use crate::input::KeyInput;
use crate::input::GLOBAL_INPUT_MANAGER;
use crate::ip::IpV4Addr;
use crate::ip::IpV4Packet;
use crate::ip::IpV4Protocol;
use crate::keyboard::KeyEvent;
use crate::mutex::Mutex;
use crate::ncm;
use crate::print::hexdump_bytes;
use crate::result::Result;
use crate::slice::Sliceable;
use crate::tcp::TcpSocket;
use crate::tcp::TcpSocketState;
use crate::tcp::TCP_CLIENT_SOCKET;
use crate::tcp::TCP_SOCKETS;
use crate::udp::UdpPacket;
use crate::usb;
use crate::usb::descriptors_under_config;
use crate::usb::descriptors_under_interface;
use crate::usb::pick_interface_with_triple;
use crate::usb::EndpointDescriptor;
use crate::usb::UsbDescriptor;
use crate::usb::UsbDeviceDescriptor;
use crate::usb::UsbDeviceDriver;
use crate::warn;
use crate::xhci::Controller;
use crate::xhci::EventFuture;
use crate::xhci::GenericTrbEntry;
use crate::xhci::NormalTrb;
use crate::xhci::TransferRing;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

// Our IPv4 address, assigned at runtime by the DHCP client (see
// `poll_dhcp` / `handle_dhcp_rx`), mirroring how `OUR_MAC` is learned
// during NCM init. It starts unspecified (0.0.0.0); until a lease
// arrives we have no address and must not answer unicast traffic.
pub static OUR_IP: Mutex<IpV4Addr> = Mutex::new(IpV4Addr::new([0, 0, 0, 0]));

// Subnet mask and default router, also learned from the DHCP reply's
// option field. Not consulted by the (link-local only) stack yet, but
// recorded so the `ip` command and future routing can use them.
pub static NETMASK: Mutex<Option<IpV4Addr>> = Mutex::new(None);
pub static ROUTER: Mutex<Option<IpV4Addr>> = Mutex::new(None);
// First DNS server from the same option field, used as the default for
// the `dns` command.
pub static DNS_SERVER: Mutex<Option<IpV4Addr>> = Mutex::new(None);

pub fn our_ip() -> IpV4Addr {
    *OUR_IP.lock()
}

pub fn set_our_ip(ip: IpV4Addr) {
    *OUR_IP.lock() = ip;
}

/// True once the DHCP client has assigned us a non-zero address.
pub fn has_ip() -> bool {
    our_ip() != IpV4Addr::new([0, 0, 0, 0])
}

pub fn netmask() -> Option<IpV4Addr> {
    *NETMASK.lock()
}

pub fn router() -> Option<IpV4Addr> {
    *ROUTER.lock()
}

pub fn dns_server() -> Option<IpV4Addr> {
    *DNS_SERVER.lock()
}

/// Pick the link-layer next hop for a destination IP: the destination
/// itself when it shares our subnet, otherwise the DHCP-learned default
/// router. With no netmask/router yet (pre-DHCP) we fall back to the
/// destination, i.e. the old link-local behaviour. Note this only
/// chooses where to send at layer 2 — the IP header still carries the
/// final destination.
pub fn next_hop(dst: IpV4Addr) -> IpV4Addr {
    if let (Some(mask), Some(router)) = (netmask(), router()) {
        let ip = our_ip().bytes();
        let m = mask.bytes();
        let d = dst.bytes();
        let on_subnet = (0..4).all(|i| (ip[i] & m[i]) == (d[i] & m[i]));
        if !on_subnet {
            return router;
        }
    }
    dst
}

// Our own MAC, learned from the device's iMacAddress descriptor during
// NCM init. Set once `run()` has finished negotiating, before the first
// frame is sent. Consumers (e.g. the `ping` command) read this to build
// outbound frames without having to thread the MAC through.
pub static OUR_MAC: Mutex<Option<EthernetAddr>> = Mutex::new(None);

// IP→MAC cache populated passively from observed traffic on bulk-IN
// (ARP packets — both requests and replies — and IPv4 frames). Lets
// outbound traffic skip an ARP round-trip when the peer has already
// announced itself, which on a cdc-ncm host is the common case.
pub static ARP_CACHE: Mutex<BTreeMap<IpV4Addr, EthernetAddr>> =
    Mutex::new(BTreeMap::new());

// In-flight `ping` request awaiting an echo reply. The rx path notes
// the round-trip into `reply_rtt` when a matching echo reply arrives.
// We only track one outstanding ping at a time — the cui dispatch is
// serialized and the command itself awaits before issuing the next.
pub struct PingPending {
    pub id: u16,
    pub seq: u16,
    pub sent_at: Duration,
    pub reply_rtt: Option<Duration>,
    pub reply_src: Option<IpV4Addr>,
}
pub static PING_PENDING: Mutex<Option<PingPending>> = Mutex::new(None);

pub fn our_mac() -> Option<EthernetAddr> {
    *OUR_MAC.lock()
}

pub fn arp_lookup(ip: IpV4Addr) -> Option<EthernetAddr> {
    ARP_CACHE.lock().get(&ip).copied()
}

pub fn learn_arp(ip: IpV4Addr, mac: EthernetAddr) {
    if mac == EthernetAddr::zero() || mac == EthernetAddr::broadcast() {
        return;
    }
    ARP_CACHE.lock().insert(ip, mac);
}

// Frames produced anywhere in the kernel that need to ride out on the
// NCM bulk-OUT endpoint. `poll_bulk_tx` drains this; everyone else
// (rx-path replies, the periodic TCP TX poller, anything else later)
// just enqueues.
static NET_TX_QUEUE: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
// Bound on the queue depth so that a stuck bulk-OUT endpoint can't
// pile up unbounded memory. When full we drop the oldest pending
// frame: the newer reply (e.g. a SYN+ACK for a fresh connection)
// matters more than a stale one already obsoleted by the peer's
// retries.
const MAX_TX_QUEUE_DEPTH: usize = 256;

/// Room left in the tx queue. A producer with more to send than the
/// link can carry can pace itself against this instead of handing over
/// frames that `enqueue_tx_frame` would have to drop.
pub fn tx_queue_free() -> usize {
    MAX_TX_QUEUE_DEPTH.saturating_sub(NET_TX_QUEUE.lock().len())
}

/// Frames still waiting to be transmitted. Zero means the last one has
/// been handed to the controller, which is the point from which a
/// caller can start timing a reply.
pub fn tx_queue_len() -> usize {
    NET_TX_QUEUE.lock().len()
}

pub fn enqueue_tx_frame(frame: Vec<u8>) {
    let mut q = NET_TX_QUEUE.lock();
    if q.len() >= MAX_TX_QUEUE_DEPTH {
        q.pop_front();
        warn!(
            "NET_TX_QUEUE: depth {MAX_TX_QUEUE_DEPTH} reached; \
             dropped oldest frame"
        );
    }
    q.push_back(frame);
}

// Parse a 12-character upper-case hex MAC string from the device's
// iMacAddress descriptor (CDC ECM 1.2 §5.4) into the 6 raw bytes.
fn parse_mac_hex_str(s: &str) -> Result<EthernetAddr> {
    if s.len() != 12 {
        return Err("MAC: expected 12-char hex string");
    }
    let mut mac = [0u8; 6];
    for (i, byte) in mac.iter_mut().enumerate() {
        let chunk = s.get(i * 2..i * 2 + 2).ok_or("MAC: short")?;
        *byte =
            u8::from_str_radix(chunk, 16).map_err(|_| "MAC: bad hex digit")?;
    }
    Ok(EthernetAddr::new(mac))
}

pub struct UsbNcmDriver;
impl UsbNcmDriver {
    pub async fn request_get_net_address(
        xhc: &Rc<Controller>,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
    ) -> Result<Vec<u8>> {
        let buf = vec![0u8; 6];
        let mut buf = Box::into_pin(buf.into_boxed_slice());
        xhc.request_transfer_from_class_interface(
            slot,
            ctrl_ep_ring,
            0x81,
            0,
            0,
            &mut buf,
        )
        .await?;
        Ok(buf.to_vec())
    }
    pub async fn request_get_ntb_parameters(
        xhc: &Rc<Controller>,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
    ) -> Result<Vec<u8>> {
        let buf = vec![0u8; 28];
        let mut buf = Box::into_pin(buf.into_boxed_slice());
        xhc.request_transfer_from_class_interface(
            slot,
            ctrl_ep_ring,
            0x80,
            0,
            0,
            &mut buf,
        )
        .await?;
        Ok(buf.to_vec())
    }
    async fn poll_int_in(
        xhc: Rc<Controller>,
        slot: u8,
        mut ring: TransferRing,
        desc: EndpointDescriptor,
    ) -> Result<()> {
        loop {
            let buf = vec![0u8; 16];
            let mut buf = Box::into_pin(buf.into_boxed_slice());
            let trb_ptr_waiting =
                ring.push(NormalTrb::new_in(&mut buf).into())?;
            let waiter = EventFuture::new_for_trb(
                &xhc.primary_event_ring,
                trb_ptr_waiting,
            );
            xhc.notify_ep(slot, desc.dci())?;

            if let Err(e) = waiter.await.map(|e| e.transfer_result_ok()) {
                info!("failed: {e:?}");
            } else {
                match buf[1] {
                    0x00 => {
                        info!(
                            "Notification: NETWORK_CONNECTION: {}",
                            if buf[2] == 1 {
                                "Connected"
                            } else {
                                "Disconnected"
                            }
                        );
                    }
                    0x2A => {
                        let downlink_bitrate = {
                            let mut v = [0u8; 4];
                            v.copy_from_slice(&buf[8..12]);
                            u32::from_le_bytes(v)
                        };
                        let uplink_bitrate = {
                            let mut v = [0u8; 4];
                            v.copy_from_slice(&buf[12..16]);
                            u32::from_le_bytes(v)
                        };
                        info!(
                            "Notification: CONNECTION_SPEED_CHANGE: \
                            up = {uplink_bitrate} bps, \
                            down = {downlink_bitrate} bps",
                        );
                    }
                    _ => {
                        info!("Notification: ?");
                        hexdump_bytes(&buf);
                    }
                }
            }
        }
    }
    /// Bulk-IN side of the NCM driver. Receives NTBs, dispatches per
    /// Ethernet frame, and *enqueues* any reply into NET_TX_QUEUE
    /// instead of sending it inline. The actual TX is owned by
    /// `poll_bulk_tx`; decoupling means a stuck bulk-OUT endpoint no
    /// longer prevents us from processing inbound FIN/RST/SYN, so the
    /// TCP state machine can still progress and a fresh connection
    /// has a chance once tx recovers.
    async fn poll_bulk_in(
        xhc: Rc<Controller>,
        slot: u8,
        mut bulk_in_ring: TransferRing,
        bulk_in_desc: EndpointDescriptor,
        our_mac: EthernetAddr,
    ) -> Result<()> {
        info!("NCM: poll_bulk_in loop starting");
        // Cumulative byte counter since task start. Reported when a
        // transfer fails so we can spot "stalls every N MB" patterns
        // tied to a specific buffer size.
        let mut bytes_rx: u64 = 0;
        loop {
            // Big enough to hold an NTB wrapping a full Ethernet
            // frame (1514 + ~28 bytes of NCM headers). The previous
            // 1024-byte buffer silently dropped any NTB longer than
            // that, which forced the peer's TCP stack into its own
            // retransmit/backoff loop on every large segment.
            let buf = vec![0u8; 4096];
            let mut buf = Box::into_pin(buf.into_boxed_slice());
            let trb_ptr_waiting =
                bulk_in_ring.push(NormalTrb::new_in(&mut buf).into())?;

            xhc.notify_ep(slot, bulk_in_desc.dci())?;

            // Wait for this TRB and nothing else. We must NOT recycle
            // the buffer or push a duplicate TRB here: an orphan TRB
            // stays in the ring ahead of the new one, so the
            // controller writes the next NTB into the orphan's buffer.
            // Nobody waits for that completion event, and the NTB is
            // dropped. `push` does not catch this: its cycle-state
            // check passes after a wrap, and the orphan is overwritten
            // while the controller may still use it. The wait is
            // therefore unbounded: waiting was already the only
            // response to a slow device, and the most common cause of
            // a long one is just an idle link, which resolves itself
            // when traffic arrives.
            let event = EventFuture::new_for_trb(
                &xhc.primary_event_ring,
                trb_ptr_waiting,
            )
            .await?;
            if let Err(e) = event.transfer_result_ok() {
                warn!(
                    "NCM bulk-in: transfer error {e:?} on TRB \
                     {trb_ptr_waiting:#x}, bytes_rx={bytes_rx}; \
                     dropping NTB"
                );
                continue;
            }
            let nth = match ncm::parse_nth16(&buf) {
                Ok(nth) => nth,
                Err(_) => continue,
            };
            let ntb_len = nth.block_length as usize;
            if ntb_len > buf.len() {
                warn!(
                    "NTB(seq={}): block_length {ntb_len} > buf {}",
                    nth.sequence,
                    buf.len()
                );
                continue;
            }
            bytes_rx = bytes_rx.saturating_add(ntb_len as u64);

            // Collect responses first so we don't borrow `buf` across an
            // await (`send_datagram` is async).
            let mut replies: Vec<Vec<u8>> = Vec::new();
            for frame in ncm::iter_ntb16_datagrams(&buf[..ntb_len]) {
                if frame.len() < 14 {
                    continue;
                }
                let eth_type = [frame[12], frame[13]];
                if eth_type == [0x08, 0x06] && frame.len() >= 42 {
                    if let Ok(req) = ArpPacket::copy_from_slice(&frame[..42]) {
                        // Whether request or reply, the sender's
                        // (ip, mac) pairing is authoritative for the
                        // cache.
                        learn_arp(req.sender_ip(), req.sender_mac());
                        if req.is_request_for(our_ip()) {
                            info!(
                                "ARP: request for {} from {} ({:?})",
                                our_ip(),
                                req.sender_ip(),
                                req.sender_mac(),
                            );
                            replies.push(
                                req.reply_to(our_mac).as_slice().to_vec(),
                            );
                        }
                    }
                } else if eth_type == [0x08, 0x00]
                    && frame.len() >= core::mem::size_of::<IpV4Packet>()
                {
                    if let Ok(ip) = IpV4Packet::copy_from_slice(
                        &frame[..core::mem::size_of::<IpV4Packet>()],
                    ) {
                        // Learn (src_ip -> src_mac) from any inbound
                        // IPv4 frame so outbound can resolve quickly.
                        learn_arp(ip.src(), ip.eth.src());
                        // UDP is handled before the unicast `dst ==
                        // our_ip` filter below: DHCP replies arrive
                        // before we even have an address. Demux by port —
                        // DHCP (67->68) configures us; DNS replies (from
                        // :53) go to the resolver; anything else is
                        // dropped.
                        if ip.protocol() == IpV4Protocol::udp()
                            && frame.len() >= core::mem::size_of::<UdpPacket>()
                        {
                            if let Ok(udp) = UdpPacket::copy_from_slice(
                                &frame[..core::mem::size_of::<UdpPacket>()],
                            ) {
                                match (udp.src_port(), udp.dst_port()) {
                                    (67, 68) => {
                                        if let Some(announce) =
                                            Self::handle_dhcp_rx(frame, our_mac)
                                        {
                                            replies.push(announce);
                                        }
                                    }
                                    (crate::dns::PORT_DNS, _) => {
                                        crate::dns::deliver_response(frame)
                                    }
                                    _ => {}
                                }
                            }
                            continue;
                        }
                        if ip.dst() != our_ip() {
                            continue;
                        }
                        // Trim to ip.total_length() to drop any
                        // Ethernet-layer padding (frames < 60 bytes).
                        let frame_total = core::mem::size_of::<
                            crate::eth::EthernetHeader,
                        >() + ip.total_length();
                        let frame_total = frame_total.min(frame.len());
                        let frame = &frame[..frame_total];
                        if ip.protocol() == IpV4Protocol::icmp()
                            && frame.len() >= core::mem::size_of::<IcmpPacket>()
                        {
                            let icmp = IcmpPacket::copy_from_slice(
                                &frame[..core::mem::size_of::<IcmpPacket>()],
                            )
                            .ok();
                            if icmp.is_some() {
                                // The echo data ("padding") follows the
                                // 8-byte ICMP header.
                                let padding = &frame
                                    [core::mem::size_of::<IcmpPacket>()..];
                                info!(
                                    "ICMP: rx from {}, padding {} bytes",
                                    ip.src(),
                                    padding.len(),
                                );
                                hexdump_bytes(padding);
                            }
                            if icmp
                                .map(|p| p.is_echo_request())
                                .unwrap_or(false)
                            {
                                match icmp::echo_reply_from_request(
                                    frame,
                                    our_mac,
                                    our_ip(),
                                ) {
                                    Ok(reply) => {
                                        info!(
                                            "ICMP: echo req from {} -> reply",
                                            ip.src(),
                                        );
                                        replies.push(reply);
                                    }
                                    Err(e) => warn!("ICMP reply build: {e}"),
                                }
                            } else if let Some(p) = icmp {
                                if p.is_echo_reply() {
                                    let mut slot = PING_PENDING.lock();
                                    if let Some(pending) = slot.as_mut() {
                                        if pending.id == p.identifier()
                                            && pending.seq == p.sequence()
                                            && pending.reply_rtt.is_none()
                                        {
                                            let now =
                                                crate::hpet::global_timestamp();
                                            pending.reply_rtt =
                                                Some(now.saturating_sub(
                                                    pending.sent_at,
                                                ));
                                            pending.reply_src = Some(ip.src());
                                        }
                                    }
                                }
                            }
                        } else if ip.protocol() == IpV4Protocol::tcp() {
                            let now = crate::hpet::global_timestamp();
                            if let Some(reply) = crate::tcp::handle_frame(
                                frame,
                                our_mac,
                                our_ip(),
                                now,
                            ) {
                                replies.push(reply);
                            }
                            // The client socket takes only what comes to
                            // its own local port.
                            if let Some(reply) = TCP_CLIENT_SOCKET.handle_rx(
                                frame,
                                our_mac,
                                our_ip(),
                                now,
                            ) {
                                replies.push(reply);
                            }
                        }
                    }
                }
            }
            for reply in replies {
                enqueue_tx_frame(reply);
            }
        }
    }
    /// Recover a stuck bulk endpoint by issuing the xHCI
    /// Stop Endpoint + Set TR Dequeue Pointer dance per spec
    /// §4.6.9 / §4.6.10. After this returns successfully the ring
    /// has been wiped back to its initial state and `push()` works
    /// from the start of the ring again. Any orphan TRBs the
    /// controller hadn't gotten around to are discarded; their
    /// `mem::forget`-ed buffers remain leaked but stop being
    /// dangling references.
    async fn recover_endpoint(
        xhc: &Rc<Controller>,
        slot: u8,
        ring: &mut TransferRing,
        desc: &EndpointDescriptor,
    ) -> Result<()> {
        let dci = desc.dci();
        warn!("NCM: recovering endpoint dci={dci} (Stop + Set TR Deq)");
        xhc.send_command(GenericTrbEntry::cmd_stop_endpoint(slot, dci))
            .await?
            .cmd_result_ok()?;
        ring.reset();
        xhc.send_command(GenericTrbEntry::cmd_set_tr_dequeue_pointer(
            slot,
            dci,
            ring.ring_phys_addr(),
            ring.dequeue_cycle_state(),
        ))
        .await?
        .cmd_result_ok()?;
        warn!("NCM: endpoint dci={dci} recovered");
        Ok(())
    }

    /// Bulk-OUT side. Owns the bulk-OUT transfer ring and drains
    /// NET_TX_QUEUE one frame at a time. We no longer announce
    /// ourselves up front: at startup we have no IP yet. The DHCP
    /// DISCOVER broadcast (see `poll_dhcp`) lets the host learn our MAC,
    /// and `handle_dhcp_rx` sends a gratuitous ARP once the lease lands.
    async fn poll_bulk_tx(
        xhc: Rc<Controller>,
        slot: u8,
        mut bulk_out_ring: TransferRing,
        bulk_out_desc: EndpointDescriptor,
    ) -> Result<()> {
        info!("NCM: poll_bulk_tx loop starting");
        let mut tx_seq: u16 = 1;
        let mut bytes_tx: u64 = 0;
        loop {
            let frame = NET_TX_QUEUE.lock().pop_front();
            match frame {
                Some(f) => {
                    let frame_len = f.len() as u64;
                    if let Err(e) = Self::send_datagram(
                        &xhc,
                        slot,
                        &mut bulk_out_ring,
                        &bulk_out_desc,
                        &f,
                        tx_seq,
                    )
                    .await
                    {
                        warn!(
                            "NCM send_datagram: {e:?}; reply dropped \
                             (bytes_tx so far = {bytes_tx})"
                        );
                        // send_datagram gave up after waiting on a
                        // wedged TRB. Run the spec-correct recovery
                        // dance so subsequent pushes work again. If
                        // even recovery fails, log and keep trying —
                        // the alternative is a permanently silent
                        // tx pipeline.
                        if let Err(rec) = Self::recover_endpoint(
                            &xhc,
                            slot,
                            &mut bulk_out_ring,
                            &bulk_out_desc,
                        )
                        .await
                        {
                            warn!("NCM bulk-OUT recovery failed: {rec:?}");
                        }
                    } else {
                        bytes_tx = bytes_tx.saturating_add(frame_len);
                    }
                    tx_seq = tx_seq.wrapping_add(1);
                }
                None => yield_execution().await,
            }
        }
    }
    /// Broadcast DHCP DISCOVERs until we are granted an address.
    /// `handle_dhcp_rx` answers the OFFER with a REQUEST, and once its
    /// ACK records a lease we stop asking. Retransmitting the DISCOVER
    /// while the handshake is in flight is how we recover from a lost
    /// OFFER or a server that refuses the address we requested.
    async fn poll_dhcp(our_mac: EthernetAddr) -> Result<()> {
        loop {
            if has_ip() {
                return Ok(());
            }
            match DhcpPacket::discover(our_mac) {
                Ok(req) => {
                    enqueue_tx_frame(req);
                    info!("DHCP: sent DISCOVER (no lease yet)");
                }
                Err(e) => warn!("DHCP: failed to build DISCOVER: {e:?}"),
            }
            sleep(Duration::from_secs(2)).await;
        }
    }
    /// Handle an inbound UDP frame that may be a DHCP reply. An OFFER is
    /// answered with a REQUEST for the offered `yiaddr`; an ACK makes
    /// that address ours. Returns the frame to send back — the REQUEST,
    /// or a gratuitous ARP announcing the freshly-leased address — or
    /// `None` when there is nothing to send.
    fn handle_dhcp_rx(frame: &[u8], our_mac: EthernetAddr) -> Option<Vec<u8>> {
        let need = core::mem::size_of::<DhcpPacket>();
        if frame.len() < need {
            return None;
        }
        let dhcp = DhcpPacket::copy_from_slice(&frame[..need]).ok()?;
        if !dhcp.is_reply_to(our_mac) {
            return None;
        }
        let yiaddr = dhcp.yiaddr();
        if yiaddr == IpV4Addr::new([0, 0, 0, 0]) {
            return None;
        }
        // Walk the option field (after the fixed 282-byte header) for the
        // message type, the server that sent it, the subnet mask and the
        // default router. Options are type/length/value, with single-byte
        // PAD (0) and END (255).
        let opts = &frame[need..];
        let mut msg_type = None;
        let mut server_id = None;
        let mut netmask = None;
        let mut router = None;
        let mut dns = None;
        let mut i = 0;
        while i < opts.len() {
            let op = opts[i];
            if op == DHCP_OPT_MESSAGE_TYPE_PADDING {
                i += 1;
                continue;
            }
            if op == DHCP_OPT_MESSAGE_TYPE_END || i + 1 >= opts.len() {
                break;
            }
            let len = opts[i + 1] as usize;
            let data_start = i + 2;
            if data_start + len > opts.len() {
                break;
            }
            let data = &opts[data_start..data_start + len];
            match op {
                DHCP_OPT_MESSAGE_TYPE if len >= 1 => msg_type = Some(data[0]),
                DHCP_OPT_SERVER_ID if len >= 4 => {
                    server_id = Some(IpV4Addr::new([
                        data[0], data[1], data[2], data[3],
                    ]))
                }
                DHCP_OPT_NETMASK if len >= 4 => {
                    netmask = Some(IpV4Addr::new([
                        data[0], data[1], data[2], data[3],
                    ]))
                }
                DHCP_OPT_ROUTER if len >= 4 => {
                    router = Some(IpV4Addr::new([
                        data[0], data[1], data[2], data[3],
                    ]))
                }
                // The option can list several servers; we only ever
                // query one, so keep the first.
                DHCP_OPT_DNS if len >= 4 => {
                    dns = Some(IpV4Addr::new([
                        data[0], data[1], data[2], data[3],
                    ]))
                }
                _ => {}
            }
            i = data_start + len;
        }
        // A reply carrying no message type at all is a plain BOOTP one,
        // which has no handshake to continue: take it as final.
        match msg_type.unwrap_or(DHCP_OPT_MESSAGE_TYPE_ACK) {
            DHCP_OPT_MESSAGE_TYPE_OFFER => {
                let Some(server) = server_id else {
                    warn!("DHCP: OFFER of {yiaddr} without a server id");
                    return None;
                };
                info!("DHCP: offered {yiaddr} by {server}, requesting it");
                match DhcpPacket::request(our_mac, yiaddr, server) {
                    Ok(req) => Some(req),
                    Err(e) => {
                        warn!("DHCP: failed to build REQUEST: {e:?}");
                        None
                    }
                }
            }
            DHCP_OPT_MESSAGE_TYPE_ACK => {
                let is_new = our_ip() != yiaddr;
                set_our_ip(yiaddr);
                if is_new {
                    info!("DHCP: assigned IP {yiaddr}");
                }
                if let Some(m) = netmask {
                    info!("DHCP: netmask {m}");
                    *NETMASK.lock() = Some(m);
                }
                if let Some(r) = router {
                    info!("DHCP: router {r}");
                    *ROUTER.lock() = Some(r);
                }
                if let Some(d) = dns {
                    info!("DHCP: dns {d}");
                    *DNS_SERVER.lock() = Some(d);
                }
                if is_new {
                    Some(
                        ArpPacket::gratuitous(our_mac, yiaddr)
                            .as_slice()
                            .to_vec(),
                    )
                } else {
                    None
                }
            }
            _ => None,
        }
    }
    async fn poll_tcp_tx(our_mac: EthernetAddr) -> Result<()> {
        loop {
            let now = crate::hpet::global_timestamp();
            for sock in TCP_SOCKETS.iter().chain([&TCP_CLIENT_SOCKET]) {
                if let Some(frame) = sock.poll_tx(our_mac, our_ip(), now) {
                    enqueue_tx_frame(frame);
                }
            }
            sleep(Duration::from_millis(20)).await;
        }
    }
    /// Turn the bytes the peer on `sock` types into key inputs; one of
    /// these tasks runs per socket in TCP_SOCKETS. What the Console
    /// prints in answer is picked up by the TcpMirror tee in print.rs,
    /// so output reaches the remotes without any explicit forwarding
    /// here.
    async fn drive_remote_console(sock: &'static TcpSocket) -> Result<()> {
        // Three-state ANSI escape decoder for the cursor keys: a
        // terminal emits `ESC [ A` for Up, `ESC [ B` for Down, etc.
        // Without this the literal 'A' would slip through as input
        // and the leading ESC + '[' would be silently dropped.
        enum Ansi {
            Normal,
            SeenEsc,
            SeenCsi,
        }
        fn plain_byte_event(b: u8) -> Option<KeyEvent> {
            match b {
                b'\r' | b'\n' => Some(KeyEvent::Enter),
                // Most terminals (cooked-mode tty, telnet, most ssh
                // clients) send DEL=0x7F for the Backspace key. Map
                // both to our "erase prev char" event.
                0x7F | 0x08 => Some(KeyEvent::Char('\x08')),
                b if b.is_ascii_graphic() || b == b' ' => {
                    Some(KeyEvent::Char(b as char))
                }
                _ => None,
            }
        }

        let mut ansi = Ansi::Normal;
        loop {
            let b = match sock.pop_rx_byte() {
                Some(b) => b,
                None => {
                    // An escape sequence that a peer left unfinished
                    // must not take the first key of the next peer.
                    if sock.state() != TcpSocketState::Established {
                        ansi = Ansi::Normal;
                    }
                    yield_execution().await;
                    continue;
                }
            };
            ansi = match ansi {
                Ansi::Normal => {
                    if b == 0x1B {
                        Ansi::SeenEsc
                    } else {
                        if let Some(e) = plain_byte_event(b) {
                            GLOBAL_INPUT_MANAGER
                                .push_key_input(KeyInput::Down(e));
                        }
                        Ansi::Normal
                    }
                }
                Ansi::SeenEsc => {
                    if b == b'[' {
                        Ansi::SeenCsi
                    } else {
                        // Stray ESC — fall back to handling this
                        // byte as if it had arrived in Normal state
                        // so we don't eat the user's next keystroke.
                        if let Some(e) = plain_byte_event(b) {
                            GLOBAL_INPUT_MANAGER
                                .push_key_input(KeyInput::Down(e));
                        }
                        Ansi::Normal
                    }
                }
                Ansi::SeenCsi => {
                    let ev = match b {
                        b'A' => Some(KeyEvent::CursorUp),
                        b'B' => Some(KeyEvent::CursorDown),
                        b'C' => Some(KeyEvent::CursorRight),
                        b'D' => Some(KeyEvent::CursorLeft),
                        _ => None,
                    };
                    if let Some(e) = ev {
                        GLOBAL_INPUT_MANAGER.push_key_input(KeyInput::Down(e));
                    }
                    Ansi::Normal
                }
            };
        }
    }
    async fn send_datagram(
        xhc: &Rc<Controller>,
        slot: u8,
        ring: &mut TransferRing,
        desc: &EndpointDescriptor,
        datagram: &[u8],
        seq: u16,
    ) -> Result<()> {
        let ntb = ncm::build_ntb16(datagram, seq, desc.max_packet_size.into());
        let buf = Box::into_pin(ntb.into_boxed_slice());
        let trb_ptr_waiting = ring.push(NormalTrb::new_out(&buf).into())?;
        xhc.notify_ep(slot, desc.dci())?;
        // Don't push duplicate TRBs on timeout (orphans corrupt the
        // ring — see `poll_bulk_in`'s comment). Wait on the original
        // TRB, re-ring the doorbell each tick, and after a bounded
        // patience give up so the caller can run the proper xHCI
        // recovery (Stop Endpoint + Set TR Dequeue Pointer).
        const SEND_GIVE_UP_AFTER: u32 = 10; // 10 * 2s = 20s
        let mut waited: u32 = 0;
        let event = loop {
            let fut = EventFuture::new_for_trb(
                &xhc.primary_event_ring,
                trb_ptr_waiting,
            );
            match with_timeout(Duration::from_secs(2), fut).await {
                Ok(ev) => break ev,
                Err(_) => {
                    waited = waited.wrapping_add(1);
                    if waited >= SEND_GIVE_UP_AFTER {
                        warn!(
                            "send_datagram: TRB {trb_ptr_waiting:#x} \
                             gave up after {}s; controller appears \
                             stuck — caller should recover the \
                             endpoint",
                            waited * 2
                        );
                        // The TRB is still in the ring referring to
                        // this buf. We can't free it until the
                        // caller does Stop Endpoint + Set TR
                        // Dequeue Pointer, which retires the orphan.
                        // Leak now; the caller will clear the ring.
                        core::mem::forget(buf);
                        return Err("send_datagram: gave up");
                    }
                    warn!(
                        "send_datagram: TRB {trb_ptr_waiting:#x} \
                         still waiting (#{waited}, len={}); \
                         re-ringing doorbell",
                        buf.len()
                    );
                    let _ = xhc.notify_ep(slot, desc.dci());
                }
            }
        };
        event.transfer_result_ok()?;
        Ok(())
    }
    async fn run(
        xhc: &Rc<Controller>,
        port: usize,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        descriptors: &[UsbDescriptor],
    ) -> Result<()> {
        let (config_desc, _, _) =
            pick_interface_with_triple(descriptors, (2, 13, 0))
                .ok_or("No USB NCM Communications interface found")?;
        info!("C: {config_desc:?}");
        let desc_under_config =
            descriptors_under_config(descriptors, config_desc.config_value());
        let mut mac_addr_index = 0;
        for d in &desc_under_config {
            if let UsbDescriptor::Interface(e) = d {
                info!("I:   {e:?}")
            } else if let UsbDescriptor::Endpoint(e) = d {
                info!("E:     {e:?}")
            } else if let UsbDescriptor::Unknown {
                desc_type: 0x30,
                payload,
                ..
            } = d
            {
                info!("SSEC:    {payload:?}")
            } else if let UsbDescriptor::Unknown {
                desc_type: 0x24, /* CS_INTERFACE [ncm_1_1] Table 6-2 */
                payload,
                ..
            } = d
            {
                let subtype = payload.first().cloned().unwrap_or_default();
                match subtype {
                    0x0F => {
                        /* Ethernet Networking Functional Descriptor [cdc_1_2
                         * Table 13] */
                        // Expected to be non-zero.
                        mac_addr_index =
                            payload.get(1).cloned().unwrap_or_default();
                    }
                    _ => {
                        info!("?   :    {d:?}")
                    }
                }
            } else if let UsbDescriptor::Unknown { .. } = d {
                info!("?   :    {d:?}")
            }
        }

        let mac_addr = with_timeout(
            Duration::from_secs(1),
            usb::StringDescriptorReader::default().read(
                xhc,
                slot,
                ctrl_ep_ring,
                mac_addr_index,
            ),
        )
        .await?
        .ok_or("NCM: iMACAddress is zero")?;
        info!("iMacAddress: {mac_addr:?}");

        //
        // Set up communications interface
        //

        let int_in_ep_desc = {
            let desc_under_com_interface =
                descriptors_under_interface(&desc_under_config, 0, 0);
            desc_under_com_interface
                .iter()
                .find_map(|d| {
                    if let usb::UsbDescriptor::Endpoint(d) = d {
                        if d.is_dir_in() && d.is_interrupt_endpoint() {
                            return Some(d);
                        }
                    }
                    None
                })
                .cloned()
                .ok_or("interrupt_in_ep_desc not found")
        }?;

        let bulk_in_ep_desc = {
            let desc_under_com_interface =
                descriptors_under_interface(&desc_under_config, 1, 1);

            desc_under_com_interface
                .iter()
                .find_map(|d| {
                    if let usb::UsbDescriptor::Endpoint(d) = d {
                        if d.is_dir_in() && d.is_bulk_endpoint() {
                            return Some(d);
                        }
                    }
                    None
                })
                .cloned()
                .ok_or("bulk_in_ep_desc not found")
        }?;

        let bulk_out_ep_desc = {
            let desc_under_com_interface =
                descriptors_under_interface(&desc_under_config, 1, 1);

            desc_under_com_interface
                .iter()
                .find_map(|d| {
                    if let usb::UsbDescriptor::Endpoint(d) = d {
                        if !d.is_dir_in() && d.is_bulk_endpoint() {
                            return Some(d);
                        }
                    }
                    None
                })
                .cloned()
                .ok_or("bulk_out_ep_desc not found")
        }?;

        let mut ring_list = usb::configure_endpoint(
            xhc,
            port,
            slot,
            &[int_in_ep_desc, bulk_in_ep_desc, bulk_out_ep_desc],
        )
        .await?;
        let int_in_ep_ring = ring_list
            .remove(&int_in_ep_desc.dci())
            .ok_or("ep_ring for interrupt in was not populated")?;
        let bulk_in_ep_ring = ring_list
            .remove(&bulk_in_ep_desc.dci())
            .ok_or("ep_ring for bulk in was not populated")?;
        let bulk_out_ep_ring = ring_list
            .remove(&bulk_out_ep_desc.dci())
            .ok_or("ep_ring for bulk out was not populated")?;

        xhc.request_set_config(slot, ctrl_ep_ring, 2).await?;
        xhc.request_set_interface(slot, ctrl_ep_ring, 0, 0).await?;
        // start operation!
        xhc.request_set_interface(slot, ctrl_ep_ring, 1, 1).await?;

        let ntbparams =
            Self::request_get_ntb_parameters(xhc, slot, ctrl_ep_ring).await?;
        info!("ntbparams: {ntbparams:?}");

        let our_mac = parse_mac_hex_str(&mac_addr)?;
        *OUR_MAC.lock() = Some(our_mac);
        info!("NCM: our MAC = {our_mac:?}, IP = {}", our_ip());

        spawn_global(Self::poll_int_in(
            xhc.clone(),
            slot,
            int_in_ep_ring,
            int_in_ep_desc,
        ));
        spawn_global(Self::poll_bulk_in(
            xhc.clone(),
            slot,
            bulk_in_ep_ring,
            bulk_in_ep_desc,
            our_mac,
        ));
        spawn_global(Self::poll_bulk_tx(
            xhc.clone(),
            slot,
            bulk_out_ep_ring,
            bulk_out_ep_desc,
        ));
        spawn_global(Self::poll_dhcp(our_mac));
        spawn_global(Self::poll_tcp_tx(our_mac));
        for sock in TCP_SOCKETS.iter() {
            spawn_global(Self::drive_remote_console(sock));
        }
        Ok(())
    }
}
impl UsbDeviceDriver for UsbNcmDriver {
    fn is_compatible(
        &self,
        descriptors: &[UsbDescriptor],
        _device_descriptor: &UsbDeviceDescriptor,
    ) -> bool {
        // Note: QEMU's usb-nic does not have this interface.
        pick_interface_with_triple(
            descriptors,
            (
                2,  /* Communications Interface Class [cdc_1_2] 4.2 */
                13, /* Network Control Model [cdc_1_2] 4.3 */
                0,
            ),
        )
        .is_some()
    }
    fn start(
        &self,
        xhc: Rc<Controller>,
        port: usize,
        slot: u8,
        mut ctrl_ep_ring: TransferRing,
        descriptors: Vec<UsbDescriptor>,
        _device_descriptor: &UsbDeviceDescriptor,
    ) {
        spawn_global(async move {
            Self::run(&xhc, port, slot, &mut ctrl_ep_ring, &descriptors).await
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::DescriptorIterator;

    fn descriptors_with_interface(triple: (u8, u8, u8)) -> Vec<UsbDescriptor> {
        let (class, subclass, protocol) = triple;
        let bytes = [
            &[9, 2, 18, 0, 1, 1, 0, 0x80, 50][..],
            &[9, 4, 0, 0, 0, class, subclass, protocol, 0],
        ]
        .concat();
        DescriptorIterator::new(&bytes).collect()
    }

    #[test_case]
    fn ncm_driver_takes_only_a_device_with_ncm_interface() {
        let device = UsbDeviceDescriptor::default();
        let ncm = descriptors_with_interface((2, 13, 0));
        assert!(UsbNcmDriver.is_compatible(&ncm, &device));
        // The interface of a boot keyboard
        let keyboard = descriptors_with_interface((3, 1, 1));
        assert!(!UsbNcmDriver.is_compatible(&keyboard, &device));
    }
    #[test_case]
    fn mac_address_comes_from_12_hex_digits() {
        assert_eq!(
            parse_mac_hex_str("525400123456"),
            Ok(EthernetAddr::new([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]))
        );
        assert!(parse_mac_hex_str("5254001234").is_err());
        assert!(parse_mac_hex_str("52540012345G").is_err());
    }

    #[test_case]
    fn learn_arp_records_the_address_of_a_host() {
        let ip = IpV4Addr::new([192, 0, 2, 1]);
        let mac = EthernetAddr::new([0x02, 0, 0, 0, 0, 0x01]);
        assert_eq!(arp_lookup(ip), None);
        learn_arp(ip, mac);
        assert_eq!(arp_lookup(ip), Some(mac));
        // A host can get a new address: the newest one wins.
        let new_mac = EthernetAddr::new([0x02, 0, 0, 0, 0, 0x02]);
        learn_arp(ip, new_mac);
        assert_eq!(arp_lookup(ip), Some(new_mac));
        ARP_CACHE.lock().clear();
    }

    #[test_case]
    fn learn_arp_ignores_addresses_that_no_host_has() {
        // The all-zero address and the broadcast address belong to no
        // single host, so they are never recorded as the address of one.
        let ip = IpV4Addr::new([192, 0, 2, 2]);
        learn_arp(ip, EthernetAddr::zero());
        assert_eq!(arp_lookup(ip), None);
        learn_arp(ip, EthernetAddr::broadcast());
        assert_eq!(arp_lookup(ip), None);
    }

    const OUR_MAC_IN_TESTS: EthernetAddr =
        EthernetAddr::new([0x52, 0x54, 0, 0x12, 0x34, 0x56]);

    // The reply of a DHCP server to `request`. The server sends back
    // the fixed part of the request (282 bytes of the frame) with its
    // own values in the fields below (RFC 2131 Figure 1 and Table 3),
    // followed by its options.
    fn dhcp_reply(request: &[u8], yiaddr: IpV4Addr, options: &[u8]) -> Vec<u8> {
        // The message comes after the Ethernet, IPv4 and UDP headers.
        const MESSAGE: usize = 14 + 20 + 8;
        let mut frame = request[..282].to_vec();
        frame[MESSAGE] = 2; // op: BOOTREPLY
        frame[MESSAGE + 16..MESSAGE + 20].copy_from_slice(&yiaddr.bytes());
        frame.extend_from_slice(options);
        frame
    }

    fn forget_the_lease() {
        set_our_ip(IpV4Addr::new([0, 0, 0, 0]));
        *NETMASK.lock() = None;
        *ROUTER.lock() = None;
        *DNS_SERVER.lock() = None;
    }

    #[test_case]
    fn handle_dhcp_rx_answers_an_offer_with_a_request() {
        let discover = DhcpPacket::discover(OUR_MAC_IN_TESTS).unwrap();
        let ip = IpV4Addr::new([10, 0, 2, 15]);
        let server = IpV4Addr::new([10, 0, 2, 2]);
        // Message type (53), 1 byte: OFFER (2). Server identifier (54),
        // 4 bytes. Then END (255).
        let options = [53, 1, 2, 54, 4, 10, 0, 2, 2, 255];
        let offer = dhcp_reply(&discover, ip, &options);
        let reply = UsbNcmDriver::handle_dhcp_rx(&offer, OUR_MAC_IN_TESTS);
        let request = DhcpPacket::request(OUR_MAC_IN_TESTS, ip, server);
        assert_eq!(reply, Some(request.unwrap()));
        // The address is not ours until the server acknowledges it.
        assert!(!has_ip());
        // An OFFER that does not name its server cannot be answered.
        let offer = dhcp_reply(&discover, ip, &[53, 1, 2, 255]);
        let reply = UsbNcmDriver::handle_dhcp_rx(&offer, OUR_MAC_IN_TESTS);
        assert_eq!(reply, None);
    }

    #[test_case]
    fn handle_dhcp_rx_takes_the_address_when_the_server_acks() {
        let ip = IpV4Addr::new([10, 0, 2, 15]);
        let server = IpV4Addr::new([10, 0, 2, 2]);
        let request = DhcpPacket::request(OUR_MAC_IN_TESTS, ip, server);
        let mut options = vec![53, 1, 5]; // Message type: ACK
        options.extend([1, 4, 255, 255, 255, 0]); // Subnet mask
        options.extend([3, 4, 10, 0, 2, 2]); // Router
        options.extend([6, 8, 10, 0, 2, 3, 8, 8, 8, 8]); // Two DNS servers
        options.push(255); // END
        let ack = dhcp_reply(&request.unwrap(), ip, &options);
        assert!(!has_ip());
        let announce = UsbNcmDriver::handle_dhcp_rx(&ack, OUR_MAC_IN_TESTS);
        assert_eq!(our_ip(), ip);
        assert_eq!(netmask(), Some(IpV4Addr::new([255, 255, 255, 0])));
        assert_eq!(router(), Some(server));
        // Of the DNS servers, the first one is kept.
        assert_eq!(dns_server(), Some(IpV4Addr::new([10, 0, 2, 3])));
        // The frame to send tells the hosts on the link our new address.
        let arp = ArpPacket::gratuitous(OUR_MAC_IN_TESTS, ip);
        assert_eq!(announce, Some(arp.as_slice().to_vec()));
        // The same ACK again brings nothing new to tell.
        let announce = UsbNcmDriver::handle_dhcp_rx(&ack, OUR_MAC_IN_TESTS);
        assert_eq!(announce, None);
        forget_the_lease();
    }

    #[test_case]
    fn handle_dhcp_rx_ignores_the_reply_to_another_client() {
        let other = EthernetAddr::new([0x02, 0, 0, 0, 0, 0x99]);
        let request = DhcpPacket::discover(other).unwrap();
        let ip = IpV4Addr::new([10, 0, 2, 16]);
        let reply = dhcp_reply(&request, ip, &[255]);
        let announce = UsbNcmDriver::handle_dhcp_rx(&reply, OUR_MAC_IN_TESTS);
        assert_eq!(announce, None);
        assert!(!has_ip());
    }

    #[test_case]
    fn next_hop_is_the_router_for_a_destination_off_our_subnet() {
        let router = IpV4Addr::new([10, 0, 2, 2]);
        let neighbor = IpV4Addr::new([10, 0, 2, 3]);
        let on_another_subnet = IpV4Addr::new([10, 0, 3, 3]);
        // Without a lease, every destination is taken as a neighbor.
        assert_eq!(next_hop(on_another_subnet), on_another_subnet);
        set_our_ip(IpV4Addr::new([10, 0, 2, 15]));
        *NETMASK.lock() = Some(IpV4Addr::new([255, 255, 255, 0]));
        *ROUTER.lock() = Some(router);
        assert_eq!(next_hop(neighbor), neighbor);
        assert_eq!(next_hop(on_another_subnet), router);
        forget_the_lease();
    }
}
