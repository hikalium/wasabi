extern crate alloc;

use crate::checksum::InternetChecksum;
use crate::checksum::InternetChecksumGenerator;
use crate::eth::EthernetAddr;
use crate::eth::EthernetHeader;
use crate::eth::EthernetType;
use crate::ip::IpV4Addr;
use crate::ip::IpV4Packet;
use crate::ip::IpV4Protocol;
use crate::mutex::Mutex;
use crate::result::Result;
use crate::slice::Sliceable;
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::size_of;
use core::sync::atomic::AtomicU16;
use core::sync::atomic::Ordering;
use core::time::Duration;

// Fixed retransmission timeout. With no RTT estimation we just pick a
// value comfortably above the typical interactive round-trip on a USB
// link (single-digit milliseconds). Too low burns the link with
// duplicates; too high makes a lost segment feel like a hang.
const TCP_RTO: Duration = Duration::from_millis(500);

// How long the connection can sit idle (no rx and no tx) before we
// emit a keepalive probe. Picked low enough that the USB link on the
// host stays out of autosuspend (default ~2s on Linux).
const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_millis(1000);

// How many segments in a row we send without an answer before we
// take the peer for gone. Without this limit, a client that crashed
// would keep the socket forever and nobody else could connect.
// RFC 9293 §3.8.3 has a TCP close the connection when a segment has
// been sent again R2 times, and asks for an R2 that comes to 100
// seconds or more. Ours comes to a few seconds, because our one
// socket serves nobody else in the meantime. We count segments and
// not seconds, so that a time in which we did not run ourselves is
// not taken for silence of the peer.
const TCP_MAX_UNANSWERED: u32 = 5;

// Conservative MSS for an Ethernet/IPv4 link without IP options:
// 1500 (MTU) - 20 (IP) - 20 (TCP) = 1460. We don't do IP fragmentation,
// so segments larger than this would be dropped at the NIC anyway.
const TCP_MSS: usize = 1460;

// TCP header per RFC 9293 §3.1, layered over IpV4Packet (which itself
// embeds the Ethernet header). Total prefix is 14 + 20 + 20 = 54 bytes
// before the TCP payload.
#[repr(packed)]
#[allow(unused)]
#[derive(Copy, Clone, Default)]
pub struct TcpPacket {
    pub ip: IpV4Packet,
    src_port: [u8; 2],
    dst_port: [u8; 2],
    seq_num: [u8; 4],
    ack_num: [u8; 4],
    // flags[0] = Data Offset (top 4 bits) | Reserved (bottom 4 bits)
    // flags[1] = control flags (CWR ECE URG ACK PSH RST SYN FIN, MSB..LSB)
    flags: [u8; 2],
    window: [u8; 2],
    pub csum: InternetChecksum,
    urgent_ptr: [u8; 2],
}
const _: () = assert!(size_of::<TcpPacket>() - size_of::<IpV4Packet>() == 20);
unsafe impl Sliceable for TcpPacket {}

impl TcpPacket {
    pub fn src_port(&self) -> u16 {
        u16::from_be_bytes(self.src_port)
    }
    pub fn set_src_port(&mut self, port: u16) {
        self.src_port = port.to_be_bytes();
    }
    pub fn dst_port(&self) -> u16 {
        u16::from_be_bytes(self.dst_port)
    }
    pub fn set_dst_port(&mut self, port: u16) {
        self.dst_port = port.to_be_bytes();
    }
    pub fn seq_num(&self) -> u32 {
        u32::from_be_bytes(self.seq_num)
    }
    pub fn set_seq_num(&mut self, seq: u32) {
        self.seq_num = seq.to_be_bytes();
    }
    pub fn ack_num(&self) -> u32 {
        u32::from_be_bytes(self.ack_num)
    }
    pub fn set_ack_num(&mut self, ack: u32) {
        self.ack_num = ack.to_be_bytes();
    }
    pub fn window(&self) -> u16 {
        u16::from_be_bytes(self.window)
    }
    pub fn set_window(&mut self, w: u16) {
        self.window = w.to_be_bytes();
    }
    pub fn header_len_bytes(&self) -> usize {
        4 * (self.flags[0] >> 4) as usize
    }
    pub fn set_header_len_nibble(&mut self, nibble: u8) {
        self.flags[0] = (nibble << 4) | (self.flags[0] & 0x0f);
    }
    pub fn is_fin(&self) -> bool {
        (self.flags[1] & (1 << 0)) != 0
    }
    pub fn set_fin(&mut self) {
        self.flags[1] |= 1 << 0;
    }
    pub fn is_syn(&self) -> bool {
        (self.flags[1] & (1 << 1)) != 0
    }
    pub fn set_syn(&mut self) {
        self.flags[1] |= 1 << 1;
    }
    pub fn is_rst(&self) -> bool {
        (self.flags[1] & (1 << 2)) != 0
    }
    pub fn set_rst(&mut self) {
        self.flags[1] |= 1 << 2;
    }
    pub fn is_ack(&self) -> bool {
        (self.flags[1] & (1 << 4)) != 0
    }
    pub fn set_ack(&mut self) {
        self.flags[1] |= 1 << 4;
    }
}

/// Internet checksum over the TCP segment with the IPv4 pseudo-header
/// prepended, per RFC 9293 §3.1. `segment` is the bytes from the TCP
/// header (including its own zeroed `csum` field) through the end of
/// the TCP payload. The result, when written into the segment's `csum`
/// field, makes a self-consistent packet (re-summing yields 0).
pub fn tcp_segment_checksum(
    segment: &[u8],
    src: IpV4Addr,
    dst: IpV4Addr,
) -> InternetChecksum {
    let mut g = InternetChecksumGenerator::new();
    g.feed(segment);
    g.feed(&src.bytes());
    g.feed(&dst.bytes());
    // 0x00 || protocol(=6 for TCP) || length-in-be-bytes.
    g.feed(&[0x00, 0x06]);
    g.feed(&(segment.len() as u16).to_be_bytes());
    g.checksum()
}

// Subset of RFC 9293 §3.3.2 states. A server socket starts in Listen
// (passive open); a client socket starts in Closed and moves to SynSent
// when it sends the first SYN (active open). Active-close states
// (FinWait*, Closing, TimeWait) are intentionally omitted — both kinds
// of socket reach the four-way close from CloseWait/LastAck only, i.e.
// the peer always closes first.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum TcpSocketState {
    Closed,
    Listen,
    SynSent,
    SynReceived,
    Established,
    LastAck,
}

struct TcpSocketInner {
    state: TcpSocketState,
    peer_mac: EthernetAddr,
    peer_ip: IpV4Addr,
    peer_port: u16,
    my_next_seq: u32,
    last_seq_to_ack: u32,
    rx_data: VecDeque<u8>,
    // Whether the connection ended because the peer stopped
    // answering (TCP_MAX_UNANSWERED). Stays until the next connection
    // starts, as `rx_data` does.
    timed_out: bool,
    // Whether the peer has ended the connection with a RST. Stays
    // until the next connection starts, as `rx_data` does.
    reset_by_peer: bool,
    // `send_buffer[0..unacked_len]` are bytes that have been transmitted
    // and are waiting for an ACK; `send_buffer[unacked_len..]` are queued
    // for first transmission. ACKs drain bytes from the front.
    send_buffer: VecDeque<u8>,
    unacked_len: usize,
    last_tx_at: Option<Duration>,
    // Updated on every rx and every tx; drives the keepalive timer.
    last_active_at: Option<Duration>,
    // Segments that `poll_tx` has sent because an answer of the peer
    // was due, since the peer last sent anything.
    unanswered: u32,
}

impl TcpSocketInner {
    /// Forget the current peer and go back to `state` (Listen for a
    /// server, Closed for a client) so the socket can be used again.
    /// Bytes already received stay in `rx_data`: the peer closing the
    /// connection is how an HTTP response ends, so the reader must still
    /// be able to collect them afterwards. They are dropped when the
    /// next connection starts.
    fn reset_connection(&mut self, state: TcpSocketState) {
        self.state = state;
        self.peer_mac = EthernetAddr::zero();
        self.peer_ip = IpV4Addr::new([0, 0, 0, 0]);
        self.peer_port = 0;
        self.last_seq_to_ack = 0;
        self.send_buffer.clear();
        self.unacked_len = 0;
        self.last_tx_at = None;
        self.unanswered = 0;
    }
}

pub struct TcpSocket {
    // Fixed for a server. A client moves on to the next port every time
    // a connection ends; see `end_connection`.
    local_port: AtomicU16,
    // Where the socket returns after a connection ends.
    initial_state: TcpSocketState,
    inner: Mutex<TcpSocketInner>,
}

/// How many remote-terminal connections can be open at once. A SYN
/// arriving while every slot is bound gets no reply; the client keeps
/// retrying until a slot frees up or it gives up.
pub const TCP_MAX_CONNECTIONS: usize = 4;

/// Global TCP listener pool used by the NCM driver for the remote
/// terminal: up to TCP_MAX_CONNECTIONS connections on port 23 at once.
pub static TCP_SOCKETS: [TcpSocket; TCP_MAX_CONNECTIONS] = [
    TcpSocket::new_server(23),
    TcpSocket::new_server(23),
    TcpSocket::new_server(23),
    TcpSocket::new_server(23),
];

/// Deliver one received TCP frame to the socket in `TCP_SOCKETS` that
/// owns it: a segment whose source (IP, port) matches an already-bound
/// socket goes to that socket, and a SYN from a new peer claims a
/// socket still in Listen. Everything else is dropped.
pub fn handle_frame(
    frame: &[u8],
    our_mac: EthernetAddr,
    our_ip: IpV4Addr,
    now: Duration,
) -> Option<Vec<u8>> {
    handle_frame_on(&TCP_SOCKETS, frame, our_mac, our_ip, now)
}

fn handle_frame_on(
    sockets: &[TcpSocket],
    frame: &[u8],
    our_mac: EthernetAddr,
    our_ip: IpV4Addr,
    now: Duration,
) -> Option<Vec<u8>> {
    if frame.len() < size_of::<TcpPacket>() {
        return None;
    }
    let in_tcp =
        TcpPacket::copy_from_slice(&frame[..size_of::<TcpPacket>()]).ok()?;
    let peer_ip = in_tcp.ip.src();
    let peer_port = in_tcp.src_port();
    for sock in sockets.iter() {
        if sock.is_bound_to(peer_ip, peer_port) {
            return sock.handle_rx(frame, our_mac, our_ip, now);
        }
    }
    if in_tcp.is_syn() {
        for sock in sockets.iter() {
            if sock.state() == TcpSocketState::Listen {
                return sock.handle_rx(frame, our_mac, our_ip, now);
            }
        }
    }
    None
}

/// The first of the ports reserved for dynamic use, 49152-65535
/// (RFC 6335 §6): the ones a client picks its local port from.
const FIRST_DYNAMIC_PORT: u16 = 49152;
/// Global TCP client socket for connections we open ourselves, used by
/// the HTTP client. One connection at a time, each from its own local
/// port; see `end_connection`.
pub static TCP_CLIENT_SOCKET: TcpSocket =
    TcpSocket::new_client(FIRST_DYNAMIC_PORT);

impl TcpSocket {
    pub const fn new_server(listen_port: u16) -> Self {
        Self::new(listen_port, TcpSocketState::Listen)
    }
    pub const fn new_client(local_port: u16) -> Self {
        Self::new(local_port, TcpSocketState::Closed)
    }
    const fn new(local_port: u16, initial_state: TcpSocketState) -> Self {
        Self {
            local_port: AtomicU16::new(local_port),
            initial_state,
            inner: Mutex::new(TcpSocketInner {
                state: initial_state,
                peer_mac: EthernetAddr::zero(),
                peer_ip: IpV4Addr::new([0, 0, 0, 0]),
                peer_port: 0,
                // RFC 9293 §3.4.1 requires an initial sequence number
                // driven by a clock. We use a fixed one for simplicity.
                my_next_seq: 1234,
                last_seq_to_ack: 0,
                rx_data: VecDeque::new(),
                timed_out: false,
                reset_by_peer: false,
                send_buffer: VecDeque::new(),
                unacked_len: 0,
                last_tx_at: None,
                last_active_at: None,
                unanswered: 0,
            }),
        }
    }
    pub fn state(&self) -> TcpSocketState {
        self.inner.lock().state
    }
    fn local_port(&self) -> u16 {
        self.local_port.load(Ordering::Relaxed)
    }
    /// Return to the initial state when a connection is over. A client
    /// also moves to the next local port, so that its next connection
    /// cannot be mistaken for this one: the server, or a NAT box on the
    /// way, may remember a connection for a while after it has closed
    /// and reject a new SYN that comes from the same address and port.
    fn end_connection(&self, inner: &mut TcpSocketInner) {
        inner.reset_connection(self.initial_state);
        if self.initial_state == TcpSocketState::Closed {
            let next = match self.local_port() {
                u16::MAX => FIRST_DYNAMIC_PORT,
                port => port + 1,
            };
            self.local_port.store(next, Ordering::Relaxed);
        }
    }
    /// Whether this socket is past Listen and tracking `(ip, port)` as
    /// its peer. Used by `handle_frame` to demux incoming segments.
    fn is_bound_to(&self, ip: IpV4Addr, port: u16) -> bool {
        let inner = self.inner.lock();
        inner.state != TcpSocketState::Listen
            && inner.peer_ip == ip
            && inner.peer_port == port
    }
    /// Snapshot of socket state for diagnostics. Uses `try_lock` so
    /// this can be called from log / panic paths without risking the
    /// 10000-spin-then-panic cycle if the socket is already locked.
    pub fn debug_summary(&self) -> Option<(TcpSocketState, usize, usize)> {
        let inner = self.inner.try_lock().ok()?;
        Some((inner.state, inner.unacked_len, inner.send_buffer.len()))
    }
    pub fn pop_rx_byte(&self) -> Option<u8> {
        self.inner.lock().rx_data.pop_front()
    }
    /// Whether the connection ended because the peer stopped
    /// answering, instead of being closed. RFC 9293 (3.10.8) tells a
    /// TCP to signal that to its user: the data that has arrived may
    /// not be all of it.
    pub fn was_timed_out(&self) -> bool {
        self.inner.lock().timed_out
    }
    /// Append bytes to the TX queue, but only while a connection is
    /// Established. Bytes produced before the first connect or after
    /// disconnect are dropped on the floor — we don't want to dump a
    /// boot-time backlog into a freshly-connected client.
    pub fn push_tx_bytes(&self, data: &[u8]) {
        let mut inner = self.inner.lock();
        if inner.state == TcpSocketState::Established {
            inner.send_buffer.extend(data.iter().copied());
        }
    }
    /// How many bytes are waiting to be sent or to be acknowledged by
    /// the peer. A sender that must not lose its bytes waits until
    /// this is 0.
    pub fn tx_pending(&self) -> usize {
        self.inner.lock().send_buffer.len()
    }
    /// Whether the peer has ended the connection with a RST instead
    /// of closing it. RFC 9293 (3.5.3) tells a TCP to advise its user
    /// of that: the data that has arrived may not be all of it.
    pub fn was_reset_by_peer(&self) -> bool {
        self.inner.lock().reset_by_peer
    }
    /// Start an active open: remember the peer, move to SynSent and
    /// return the SYN frame to transmit. Like `handle_rx` and `poll_tx`,
    /// this doesn't send anything itself; the caller transmits the
    /// returned frame. Only a Closed (client) socket can connect;
    /// otherwise an error is returned. The SYN is retransmitted by
    /// `poll_tx` until the peer's SYN+ACK arrives.
    pub fn connect(
        &self,
        our_mac: EthernetAddr,
        our_ip: IpV4Addr,
        peer_mac: EthernetAddr,
        peer_ip: IpV4Addr,
        peer_port: u16,
        now: Duration,
    ) -> Result<Vec<u8>> {
        let mut inner = self.inner.lock();
        if inner.state != TcpSocketState::Closed {
            return Err("TcpSocket::connect: socket is not Closed");
        }
        inner.rx_data.clear();
        inner.timed_out = false;
        inner.reset_by_peer = false;
        inner.peer_mac = peer_mac;
        inner.peer_ip = peer_ip;
        inner.peer_port = peer_port;
        let seq = inner.my_next_seq;
        // SYN consumes one seq-space slot.
        inner.my_next_seq = seq.wrapping_add(1);
        inner.state = TcpSocketState::SynSent;
        inner.last_tx_at = Some(now);
        inner.last_active_at = Some(now);
        drop(inner);
        Ok(build_segment(
            our_mac,
            peer_mac,
            our_ip,
            peer_ip,
            self.local_port(),
            peer_port,
            seq,
            None,
            true,
            false,
            &[],
        ))
    }
    /// Give up on the current connection and return to the initial
    /// state without telling the peer. For a caller that has waited long
    /// enough for a connection or a reply that never came.
    pub fn abort(&self) {
        self.end_connection(&mut self.inner.lock());
    }

    /// Drive the state machine for one received frame
    /// (Ethernet+IPv4+TCP+data). Returns the immediate reply frame, if
    /// any (SYN+ACK on SYN, ACK on data, FIN+ACK on FIN, etc.).
    /// `now` records arrival time for the keepalive timer.
    pub fn handle_rx(
        &self,
        frame: &[u8],
        our_mac: EthernetAddr,
        our_ip: IpV4Addr,
        now: Duration,
    ) -> Option<Vec<u8>> {
        if frame.len() < size_of::<TcpPacket>() {
            return None;
        }
        let in_tcp =
            TcpPacket::copy_from_slice(&frame[..size_of::<TcpPacket>()])
                .ok()?;
        if in_tcp.dst_port() != self.local_port() {
            return None;
        }

        let tcp_total = in_tcp.ip.total_length()
            - (size_of::<IpV4Packet>() - size_of::<EthernetHeader>());
        let header_len = in_tcp.header_len_bytes();
        if header_len < 20 || tcp_total < header_len {
            return None;
        }
        let data_start = size_of::<IpV4Packet>() + header_len;
        let data_end = size_of::<IpV4Packet>()
            + tcp_total.min(frame.len() - size_of::<IpV4Packet>());
        let data: &[u8] = if data_end > data_start {
            &frame[data_start..data_end]
        } else {
            &[]
        };

        let mut inner = self.inner.lock();
        // A connection is identified by the addresses and ports of both
        // ends (RFC 9293 3.4.1). Once we have a peer, a segment from any
        // other address or port is not a part of this connection.
        if inner.state != TcpSocketState::Listen
            && (in_tcp.ip.src() != inner.peer_ip
                || in_tcp.src_port() != inner.peer_port)
        {
            return None;
        }
        inner.last_active_at = Some(now);
        inner.unanswered = 0;

        // RST teardown: if the peer reset us at any point, drop straight
        // back to the initial state (Listen so the next SYN can be
        // accepted, or Closed so the client can connect again). Without
        // this the socket can wedge in Established forever after a peer
        // crash or middlebox reset. A RST answering our SYN means the
        // peer refused the connection.
        if in_tcp.is_rst() {
            // Only a connection that was Established is "reset": a
            // RST for a SYN is a refusal, and after the FIN of the
            // peer nothing more was going to arrive.
            inner.reset_by_peer |= inner.state == TcpSocketState::Established;
            self.end_connection(&mut inner);
            return None;
        }

        let prev_state = inner.state;
        let mut seq_to_ack = in_tcp.seq_num();
        let seq = inner.my_next_seq;
        let mut send_syn = false;
        let mut send_fin = false;

        match prev_state {
            TcpSocketState::Closed => {
                return None;
            }
            TcpSocketState::Listen => {
                if !in_tcp.is_syn() {
                    return None;
                }
                // SYN consumes one seq-space slot.
                seq_to_ack = seq_to_ack.wrapping_add(1);
                send_syn = true;
                inner.rx_data.clear();
                inner.timed_out = false;
                inner.reset_by_peer = false;
                inner.peer_mac = in_tcp.ip.eth.src();
                inner.peer_ip = in_tcp.ip.src();
                inner.peer_port = in_tcp.src_port();
                inner.my_next_seq = seq.wrapping_add(1);
                inner.state = TcpSocketState::SynReceived;
            }
            TcpSocketState::SynSent => {
                // Wait for the SYN+ACK that acknowledges our SYN, then
                // ACK the peer's SYN to complete the handshake.
                if !in_tcp.is_syn()
                    || !in_tcp.is_ack()
                    || in_tcp.ack_num() != inner.my_next_seq
                {
                    return None;
                }
                seq_to_ack = seq_to_ack.wrapping_add(1);
                inner.state = TcpSocketState::Established;
                inner.last_tx_at = None;
            }
            TcpSocketState::SynReceived => {
                if !in_tcp.is_ack() || in_tcp.ack_num() != inner.my_next_seq {
                    return None;
                }
                inner.state = TcpSocketState::Established;
                inner.last_seq_to_ack = in_tcp.seq_num();
                inner.last_tx_at = None;
                return None;
            }
            TcpSocketState::Established => {
                // Free any of our previously-sent bytes the peer has
                // now ACKed. The wrapping subtraction handles seq-space
                // wrap correctly: a stale or out-of-range ack_num
                // produces a value larger than `unacked_len` and is
                // ignored.
                if in_tcp.is_ack() && inner.unacked_len > 0 {
                    let first_unacked_seq = inner
                        .my_next_seq
                        .wrapping_sub(inner.unacked_len as u32);
                    let acked = in_tcp.ack_num().wrapping_sub(first_unacked_seq)
                        as usize;
                    if acked > 0 && acked <= inner.unacked_len {
                        inner.send_buffer.drain(..acked);
                        inner.unacked_len -= acked;
                        if inner.unacked_len == 0 {
                            inner.last_tx_at = None;
                        }
                    }
                }
                if in_tcp.seq_num() != inner.last_seq_to_ack {
                    // The segment does not start at the byte we expect
                    // next: it was sent again because our ACK was lost,
                    // or it arrived out of order. Do not take its data;
                    // send the same ACK again so the peer learns where
                    // to continue.
                    seq_to_ack = inner.last_seq_to_ack;
                } else {
                    if !data.is_empty() {
                        inner.rx_data.extend(data.iter().copied());
                        seq_to_ack = seq_to_ack.wrapping_add(data.len() as u32);
                    }
                    if in_tcp.is_fin() {
                        seq_to_ack = seq_to_ack.wrapping_add(1);
                        send_fin = true;
                        inner.state = TcpSocketState::LastAck;
                        inner.my_next_seq = seq.wrapping_add(1);
                    }
                    if data.is_empty() && !in_tcp.is_fin() {
                        // Bare ACK from peer (e.g., ACKing our data) — nothing
                        // to send back.
                        return None;
                    }
                }
            }
            TcpSocketState::LastAck => {
                // Only the ACK of our FIN ends the connection (RFC 9293
                // §3.10.7.4). An ACK that the peer sent before our FIN
                // reached it has a smaller number and is ignored.
                if in_tcp.is_ack() && in_tcp.ack_num() == inner.my_next_seq {
                    self.end_connection(&mut inner);
                }
                return None;
            }
        }

        inner.last_seq_to_ack = seq_to_ack;
        if send_syn || send_fin {
            // The peer has to acknowledge our SYN or FIN. `poll_tx`
            // sends it again while the ACK does not come.
            inner.last_tx_at = Some(now);
        }
        let peer_mac = inner.peer_mac;
        let peer_ip = inner.peer_ip;
        let peer_port = inner.peer_port;
        drop(inner);

        Some(build_segment(
            our_mac,
            peer_mac,
            our_ip,
            peer_ip,
            self.local_port(),
            peer_port,
            seq,
            Some(seq_to_ack),
            send_syn,
            send_fin,
            &[],
        ))
    }

    /// Periodic transmit pump. Returns at most one segment per call:
    /// either a retransmit of the oldest unacked bytes (if RTO has
    /// elapsed since they were last sent), or a fresh segment carrying
    /// any newly queued bytes.
    ///
    /// `now` is the caller's monotonic clock — pulled from
    /// `hpet::global_timestamp` in production, an arbitrary `Duration`
    /// in unit tests.
    /// `poll_tx` asks this before it sends a segment only because the
    /// peer has not answered in time: a SYN, a FIN or data once more,
    /// or a keepalive probe. The segment is counted, until the peer
    /// has left TCP_MAX_UNANSWERED of them without an answer.
    fn gives_up_on_the_peer(&self, inner: &mut TcpSocketInner) -> bool {
        if inner.unanswered < TCP_MAX_UNANSWERED {
            inner.unanswered += 1;
            return false;
        }
        // Only in Established may the user still wait for data.
        // After the FIN of the peer nothing more was going to arrive.
        inner.timed_out = inner.state == TcpSocketState::Established;
        self.end_connection(inner);
        true
    }

    pub fn poll_tx(
        &self,
        our_mac: EthernetAddr,
        our_ip: IpV4Addr,
        now: Duration,
    ) -> Option<Vec<u8>> {
        let mut inner = self.inner.lock();
        if inner.state == TcpSocketState::SynSent {
            // Our SYN (or the peer's SYN+ACK) may have been lost:
            // resend the SYN once the RTO has elapsed. We go on until
            // the caller of `connect` gives up (RFC 9293 §3.8.3).
            let since =
                inner.last_tx_at.map_or(TCP_RTO, |t| now.saturating_sub(t));
            if since < TCP_RTO {
                return None;
            }
            inner.last_tx_at = Some(now);
            let seq = inner.my_next_seq.wrapping_sub(1);
            let peer_mac = inner.peer_mac;
            let peer_ip = inner.peer_ip;
            let peer_port = inner.peer_port;
            drop(inner);
            return Some(build_segment(
                our_mac,
                peer_mac,
                our_ip,
                peer_ip,
                self.local_port(),
                peer_port,
                seq,
                None,
                true,
                false,
                &[],
            ));
        }
        let state = inner.state;
        if state == self.initial_state {
            return None;
        }
        if state == TcpSocketState::SynReceived
            || state == TcpSocketState::LastAck
        {
            // Our SYN+ACK or FIN+ACK waits for the ACK of the peer.
            // Either of the two may have been lost, so the same
            // segment is sent again each time the RTO has passed
            // (RFC 9293 §3.10.8). A SYN and a FIN take one sequence
            // number each: it is the one before `my_next_seq`.
            let since =
                inner.last_tx_at.map_or(TCP_RTO, |t| now.saturating_sub(t));
            if since < TCP_RTO || self.gives_up_on_the_peer(&mut inner) {
                return None;
            }
            inner.last_tx_at = Some(now);
            let seq = inner.my_next_seq.wrapping_sub(1);
            let seq_to_ack = inner.last_seq_to_ack;
            let peer_mac = inner.peer_mac;
            let peer_ip = inner.peer_ip;
            let peer_port = inner.peer_port;
            drop(inner);
            return Some(build_segment(
                our_mac,
                peer_mac,
                our_ip,
                peer_ip,
                self.local_port(),
                peer_port,
                seq,
                Some(seq_to_ack),
                state == TcpSocketState::SynReceived,
                state == TcpSocketState::LastAck,
                &[],
            ));
        }

        // Three things this tick might do, in priority order:
        //   1. retransmit unacked bytes whose RTO has elapsed
        //   2. ship newly queued bytes
        //   3. emit a keepalive probe if the connection has been idle
        let need_retransmit = inner.unacked_len > 0
            && inner
                .last_tx_at
                .map_or(true, |t| now.saturating_sub(t) >= TCP_RTO);
        let has_fresh = inner.send_buffer.len() > inner.unacked_len;

        let (data, seq) = if need_retransmit {
            if self.gives_up_on_the_peer(&mut inner) {
                return None;
            }
            // Cap retransmit at MSS so an unbounded unacked window
            // doesn't produce an oversized Ethernet frame the NIC
            // would drop. The rest stays unacked and will be picked
            // up on a later RTO tick.
            let take_n = inner.unacked_len.min(TCP_MSS);
            let bytes: Vec<u8> =
                inner.send_buffer.iter().take(take_n).copied().collect();
            let first_unacked_seq =
                inner.my_next_seq.wrapping_sub(inner.unacked_len as u32);
            inner.last_tx_at = Some(now);
            (bytes, first_unacked_seq)
        } else if has_fresh {
            // Same MSS cap on the fresh-data path. Larger pushes
            // drain across multiple poll_tx ticks.
            let bytes: Vec<u8> = inner
                .send_buffer
                .iter()
                .skip(inner.unacked_len)
                .take(TCP_MSS)
                .copied()
                .collect();
            let seq = inner.my_next_seq;
            inner.my_next_seq = seq.wrapping_add(bytes.len() as u32);
            inner.unacked_len += bytes.len();
            inner.last_tx_at = Some(now);
            (bytes, seq)
        } else {
            // Keepalive: nothing to send, but if the connection has
            // been idle for KEEPALIVE_INTERVAL, send a pure ACK with
            // seq = SND.NXT - 1. Peer treats it as a duplicate of an
            // already-received byte and responds with a current ACK,
            // which lands as activity and resets our timer.
            let last = inner.last_active_at.unwrap_or(Duration::ZERO);
            if now.saturating_sub(last) < TCP_KEEPALIVE_INTERVAL
                || self.gives_up_on_the_peer(&mut inner)
            {
                return None;
            }
            (Vec::new(), inner.my_next_seq.wrapping_sub(1))
        };

        inner.last_active_at = Some(now);
        let seq_to_ack = inner.last_seq_to_ack;
        let peer_mac = inner.peer_mac;
        let peer_ip = inner.peer_ip;
        let peer_port = inner.peer_port;
        drop(inner);

        Some(build_segment(
            our_mac,
            peer_mac,
            our_ip,
            peer_ip,
            self.local_port(),
            peer_port,
            seq,
            Some(seq_to_ack),
            false,
            false,
            &data,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn build_segment(
    our_mac: EthernetAddr,
    peer_mac: EthernetAddr,
    our_ip: IpV4Addr,
    peer_ip: IpV4Addr,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack_seq: Option<u32>,
    syn: bool,
    fin: bool,
    data: &[u8],
) -> Vec<u8> {
    let total_frame_len = size_of::<TcpPacket>() + data.len();
    let mut bytes = vec![0u8; total_frame_len];

    let eth = EthernetHeader::new(peer_mac, our_mac, EthernetType::ip_v4());
    let mut tcp = TcpPacket {
        ip: IpV4Packet::new(
            eth,
            peer_ip,
            our_ip,
            IpV4Protocol::tcp(),
            20 + data.len(),
        ),
        ..TcpPacket::default()
    };
    tcp.set_src_port(src_port);
    tcp.set_dst_port(dst_port);
    tcp.set_seq_num(seq);
    tcp.set_window(0xFFFF);
    tcp.set_header_len_nibble(5);
    if let Some(a) = ack_seq {
        tcp.set_ack();
        tcp.set_ack_num(a);
    }
    if syn {
        tcp.set_syn();
    }
    if fin {
        tcp.set_fin();
    }
    tcp.ip.recompute_checksum();

    bytes[..size_of::<TcpPacket>()].copy_from_slice(tcp.as_slice());
    bytes[size_of::<TcpPacket>()..].copy_from_slice(data);

    let segment_off = size_of::<IpV4Packet>();
    let csum = tcp_segment_checksum(&bytes[segment_off..], our_ip, peer_ip);
    let csum_off_in_tcp = 16; // offset of csum within the TCP header
    bytes[segment_off + csum_off_in_tcp..segment_off + csum_off_in_tcp + 2]
        .copy_from_slice(&csum.bytes());

    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test_case]
    fn tcp_packet_header_size_is_20() {
        assert_eq!(size_of::<TcpPacket>() - size_of::<IpV4Packet>(), 20);
    }

    #[test_case]
    fn tcp_flags_roundtrip() {
        let mut p = TcpPacket::default();
        assert!(!p.is_syn() && !p.is_ack() && !p.is_fin() && !p.is_rst());
        p.set_syn();
        assert!(p.is_syn() && !p.is_ack() && !p.is_fin() && !p.is_rst());
        p.set_ack();
        assert!(p.is_syn() && p.is_ack() && !p.is_fin() && !p.is_rst());
        let mut q = TcpPacket::default();
        q.set_fin();
        assert!(q.is_fin() && !q.is_syn() && !q.is_ack() && !q.is_rst());
        let mut r = TcpPacket::default();
        r.set_rst();
        assert!(r.is_rst() && !r.is_syn() && !r.is_ack() && !r.is_fin());
    }

    #[test_case]
    fn tcp_header_len_nibble_round_trip() {
        let mut p = TcpPacket::default();
        p.set_header_len_nibble(5);
        assert_eq!(p.header_len_bytes(), 20);
        // Setting Data Offset must not clobber the control flags.
        p.set_syn();
        p.set_header_len_nibble(8);
        assert_eq!(p.header_len_bytes(), 32);
        assert!(p.is_syn());
    }

    fn build_client_segment(
        peer_mac: EthernetAddr,
        peer_ip: IpV4Addr,
        peer_port: u16,
        our_mac: EthernetAddr,
        our_ip: IpV4Addr,
        listen_port: u16,
        seq: u32,
        ack_seq: Option<u32>,
        syn: bool,
        fin: bool,
        data: &[u8],
    ) -> Vec<u8> {
        // Reuse build_segment with peer/us swapped.
        super::build_segment(
            peer_mac,
            our_mac,
            peer_ip,
            our_ip,
            peer_port,
            listen_port,
            seq,
            ack_seq,
            syn,
            fin,
            data,
        )
    }

    fn parse_reply(reply: &[u8]) -> TcpPacket {
        TcpPacket::copy_from_slice(&reply[..size_of::<TcpPacket>()]).unwrap()
    }

    const PEER_MAC: EthernetAddr =
        EthernetAddr::new([0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA]);
    const PEER_IP: IpV4Addr = IpV4Addr::new([10, 0, 2, 2]);
    const OUR_MAC: EthernetAddr =
        EthernetAddr::new([0x11, 0x11, 0x11, 0x11, 0x11, 0x11]);
    const OUR_IP: IpV4Addr = IpV4Addr::new([10, 0, 2, 15]);

    #[test_case]
    fn handle_rx_listen_to_syn_received() {
        let sock = TcpSocket::new_server(23);
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5000,
            None,
            true,
            false,
            &[],
        );
        let reply = sock
            .handle_rx(&syn, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let r = parse_reply(&reply);
        assert!(r.is_syn() && r.is_ack());
        assert_eq!(r.ack_num(), 5001); // SYN consumed one seq
        assert_eq!(r.src_port(), 23);
        assert_eq!(r.dst_port(), 12345);
        assert_eq!(sock.state(), TcpSocketState::SynReceived);
    }

    #[test_case]
    fn handle_rx_synreceived_to_established() {
        let sock = TcpSocket::new_server(23);
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5000,
            None,
            true,
            false,
            &[],
        );
        let synack = sock
            .handle_rx(&syn, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let r = parse_reply(&synack);
        let our_seq_plus_1 = r.seq_num().wrapping_add(1);

        // Client's ACK of the SYN+ACK.
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5001,
            Some(our_seq_plus_1),
            false,
            false,
            &[],
        );
        let reply = sock.handle_rx(&ack, OUR_MAC, OUR_IP, Duration::ZERO);
        assert!(reply.is_none());
        assert_eq!(sock.state(), TcpSocketState::Established);
    }

    fn established_socket() -> (TcpSocket, u32) {
        let sock = TcpSocket::new_server(23);
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5000,
            None,
            true,
            false,
            &[],
        );
        let synack = sock
            .handle_rx(&syn, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let our_seq_plus_1 = parse_reply(&synack).seq_num().wrapping_add(1);
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5001,
            Some(our_seq_plus_1),
            false,
            false,
            &[],
        );
        sock.handle_rx(&ack, OUR_MAC, OUR_IP, Duration::ZERO);
        (sock, 5001)
    }

    #[test_case]
    fn push_tx_bytes_keeps_bytes_only_while_connected() {
        // Nobody is connected: what the OS prints now is not kept for
        // the client that connects later.
        let sock = TcpSocket::new_server(23);
        sock.push_tx_bytes(b"boot log");
        assert!(sock.inner.lock().send_buffer.is_empty());
        let (sock, _) = established_socket();
        sock.push_tx_bytes(b"hello");
        let segment = sock.poll_tx(OUR_MAC, OUR_IP, Duration::ZERO).unwrap();
        assert_eq!(&segment[size_of::<TcpPacket>()..], b"hello");
    }

    #[test_case]
    fn handle_rx_data_acks_and_buffers() {
        let (sock, client_seq) = established_socket();
        let data = b"hello";
        let seg = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq,
            Some(0),
            false,
            false,
            data,
        );
        let reply = sock
            .handle_rx(&seg, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let r = parse_reply(&reply);
        assert!(r.is_ack());
        assert!(!r.is_syn() && !r.is_fin());
        assert_eq!(r.ack_num(), client_seq.wrapping_add(data.len() as u32));
        // rx_data was populated with the payload.
        let mut got = Vec::new();
        while let Some(b) = sock.pop_rx_byte() {
            got.push(b);
        }
        assert_eq!(got, data);
    }

    #[test_case]
    fn handle_rx_takes_data_sent_again_only_once() {
        let (sock, client_seq) = established_socket();
        let data = b"hello";
        let seg = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq,
            Some(0),
            false,
            false,
            data,
        );
        let next = client_seq.wrapping_add(data.len() as u32);
        let reply = sock
            .handle_rx(&seg, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        assert_eq!(parse_reply(&reply).ack_num(), next);
        // Our ACK was lost and the client sends the same bytes again:
        // we answer with the same ACK and do not take the bytes twice.
        let reply = sock
            .handle_rx(&seg, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let r = parse_reply(&reply);
        assert!(r.is_ack());
        assert!(!r.is_syn() && !r.is_fin());
        assert_eq!(r.ack_num(), client_seq.wrapping_add(data.len() as u32));
        let mut got = Vec::new();
        while let Some(b) = sock.pop_rx_byte() {
            got.push(b);
        }
        assert_eq!(got, data);
    }

    #[test_case]
    fn poll_tx_keeps_bytes_until_acked() {
        let (sock, _client_seq) = established_socket();
        sock.push_tx_bytes(b"hello");
        // First poll: ships the data, advances my_next_seq.
        let seg1 = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(0))
            .unwrap();
        let p1 = parse_reply(&seg1);
        let first_seq = p1.seq_num();
        // Within RTO and no new data: nothing to do.
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(100))
            .is_none());
        // The bytes have been sent, but they are pending until the ACK.
        assert_eq!(sock.tx_pending(), 5);
        // ACK arrives covering the 5 bytes.
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5001,
            Some(first_seq.wrapping_add(5)),
            false,
            false,
            &[],
        );
        sock.handle_rx(&ack, OUR_MAC, OUR_IP, Duration::from_millis(700));
        assert_eq!(sock.tx_pending(), 0);
        // Past RTO but still within the keepalive window, with nothing
        // unacked: no segment to send.
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(900))
            .is_none());
    }

    #[test_case]
    fn poll_tx_retransmits_after_rto() {
        let (sock, _) = established_socket();
        sock.push_tx_bytes(b"hello");
        let seg1 = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(0))
            .unwrap();
        let p1 = parse_reply(&seg1);
        let original_seq = p1.seq_num();

        // Within RTO -> nothing.
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(400))
            .is_none());

        // After RTO with no ACK: retransmit. Same seq, same payload.
        let seg2 = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(600))
            .unwrap();
        let p2 = parse_reply(&seg2);
        assert_eq!(p2.seq_num(), original_seq);
        assert_eq!(seg2.len(), seg1.len());
        assert_eq!(
            &seg2[size_of::<TcpPacket>()..],
            &seg1[size_of::<TcpPacket>()..]
        );
    }

    #[test_case]
    fn poll_tx_fresh_data_after_partial_ack() {
        let (sock, _) = established_socket();
        sock.push_tx_bytes(b"hello");
        let seg1 = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(0))
            .unwrap();
        let first_seq = parse_reply(&seg1).seq_num();

        // ACK the 5 bytes, queue 3 more.
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5001,
            Some(first_seq.wrapping_add(5)),
            false,
            false,
            &[],
        );
        sock.handle_rx(&ack, OUR_MAC, OUR_IP, Duration::ZERO);
        sock.push_tx_bytes(b"abc");

        // Next poll sends the fresh 3 bytes with seq right after "hello".
        let seg2 = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(100))
            .unwrap();
        let p2 = parse_reply(&seg2);
        assert_eq!(p2.seq_num(), first_seq.wrapping_add(5));
        assert_eq!(&seg2[size_of::<TcpPacket>()..], b"abc");
    }

    #[test_case]
    fn poll_tx_caps_segment_at_mss_for_fresh_data() {
        let (sock, _) = established_socket();
        // Push more than one MSS of data.
        let big = alloc::vec![b'A'; TCP_MSS * 3];
        sock.push_tx_bytes(&big);
        let seg = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(0))
            .unwrap();
        // The full Ethernet+IP+TCP+payload frame should not exceed
        // the size_of::<TcpPacket>() + TCP_MSS bound.
        assert!(seg.len() <= size_of::<TcpPacket>() + TCP_MSS);
        assert_eq!(seg.len() - size_of::<TcpPacket>(), TCP_MSS);
    }

    #[test_case]
    fn poll_tx_caps_segment_at_mss_on_retransmit() {
        let (sock, _) = established_socket();
        // First send: ships TCP_MSS bytes, advances unacked_len.
        let big = alloc::vec![b'B'; TCP_MSS * 2];
        sock.push_tx_bytes(&big);
        let _ = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(0))
            .unwrap();
        // Force a retransmit by jumping past RTO with no ACK.
        let seg = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(600))
            .unwrap();
        assert_eq!(seg.len() - size_of::<TcpPacket>(), TCP_MSS);
    }

    #[test_case]
    fn send_buffer_drains_across_many_poll_tx_acks() {
        // A round-trip-y simulation: push 5 * MSS bytes, then for each
        // poll_tx send + ACK pair confirm send_buffer shrinks
        // monotonically and seq numbers march forward correctly.
        let (sock, _) = established_socket();
        let payload = alloc::vec![b'C'; TCP_MSS * 5];
        sock.push_tx_bytes(&payload);

        let mut now = Duration::from_millis(0);
        let mut total_sent: u32 = 0;
        for _ in 0..5 {
            let seg = sock.poll_tx(OUR_MAC, OUR_IP, now).unwrap();
            let p = parse_reply(&seg);
            let payload_len = (seg.len() - size_of::<TcpPacket>()) as u32;
            assert_eq!(payload_len, TCP_MSS as u32);
            // ACK the bytes we just sent.
            let ack = build_client_segment(
                PEER_MAC,
                PEER_IP,
                12345,
                OUR_MAC,
                OUR_IP,
                23,
                5001,
                Some(p.seq_num().wrapping_add(payload_len)),
                false,
                false,
                &[],
            );
            sock.handle_rx(&ack, OUR_MAC, OUR_IP, now);
            total_sent += payload_len;
            now = now + Duration::from_millis(10);
        }
        // After all five chunks ACKed, retransmit pressure should be
        // gone and there should be nothing left to send.
        assert_eq!(total_sent, (TCP_MSS * 5) as u32);
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, now + Duration::from_millis(10))
            .is_none());
    }

    #[test_case]
    fn poll_tx_emits_keepalive_when_idle() {
        let (sock, _) = established_socket();
        // Right after connect, we're not yet "idle" — last_active_at
        // was set during the handshake (Duration::ZERO).
        // Inside KEEPALIVE_INTERVAL: nothing to send.
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(500))
            .is_none());
        // Past KEEPALIVE_INTERVAL: send a keepalive.
        let seg = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(1500))
            .unwrap();
        let r = parse_reply(&seg);
        assert!(r.is_ack());
        assert!(!r.is_syn() && !r.is_fin());
        // No data payload — segment is just the TCP header.
        assert_eq!(seg.len(), size_of::<TcpPacket>());
        // seq is SND.NXT - 1 (the "old byte" probe trick).
        // After established_socket, my_next_seq is the original ISN+1
        // from the SYN, with no data sent yet. So keepalive seq is
        // my_next_seq - 1 = ISN.
        // The exact ISN is internal, so check the relationship:
        // a fresh push then poll_tx uses my_next_seq, which == seq + 1.
        sock.push_tx_bytes(b"x");
        let next = sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(1500))
            .unwrap();
        let r2 = parse_reply(&next);
        assert_eq!(r2.seq_num(), r.seq_num().wrapping_add(1));
    }

    #[test_case]
    fn poll_tx_sends_the_syn_ack_again_until_it_is_acked() {
        let sock = TcpSocket::new_server(23);
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5000,
            None,
            true,
            false,
            &[],
        );
        let syn_ack = sock
            .handle_rx(&syn, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let first = parse_reply(&syn_ack);
        // Nothing is sent before the RTO has passed.
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(100))
            .is_none());
        // Then the same SYN+ACK goes out again, and the next one is
        // due one more RTO later.
        let again = sock.poll_tx(OUR_MAC, OUR_IP, TCP_RTO).unwrap();
        let again = parse_reply(&again);
        assert!(again.is_syn() && again.is_ack());
        assert_eq!(again.seq_num(), first.seq_num());
        assert_eq!(again.ack_num(), first.ack_num());
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(600))
            .is_none());
        assert_eq!(sock.state(), TcpSocketState::SynReceived);
        // The ACK of the client still completes the handshake.
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5001,
            Some(first.seq_num().wrapping_add(1)),
            false,
            false,
            &[],
        );
        sock.handle_rx(&ack, OUR_MAC, OUR_IP, Duration::from_millis(700));
        assert_eq!(sock.state(), TcpSocketState::Established);
    }

    #[test_case]
    fn poll_tx_sends_the_fin_again_until_it_is_acked() {
        let (sock, client_seq) = established_socket();
        let fin = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq,
            Some(0),
            false,
            true,
            &[],
        );
        let fin_ack = sock
            .handle_rx(&fin, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let first = parse_reply(&fin_ack);
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(100))
            .is_none());
        let again = sock.poll_tx(OUR_MAC, OUR_IP, TCP_RTO).unwrap();
        let again = parse_reply(&again);
        assert!(again.is_fin() && again.is_ack());
        assert_eq!(again.seq_num(), first.seq_num());
        assert_eq!(again.ack_num(), first.ack_num());
        assert_eq!(sock.state(), TcpSocketState::LastAck);
        // The ACK of our FIN ends the connection, and with it the
        // sending.
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq.wrapping_add(1),
            Some(first.seq_num().wrapping_add(1)),
            false,
            false,
            &[],
        );
        sock.handle_rx(&ack, OUR_MAC, OUR_IP, Duration::from_millis(600));
        assert_eq!(sock.state(), TcpSocketState::Listen);
        assert!(sock
            .poll_tx(OUR_MAC, OUR_IP, Duration::from_millis(1100))
            .is_none());
    }

    /// Calls `poll_tx` once every `step`, from `step * first` on,
    /// while nothing arrives from the peer. Returns how many segments
    /// went out before the socket gave the peer up.
    fn sends_until_listen(sock: &TcpSocket, step: Duration, first: u32) -> u32 {
        let mut sent = 0;
        for i in first..100 {
            if sock.poll_tx(OUR_MAC, OUR_IP, step * i).is_some() {
                sent += 1;
            }
            if sock.state() == TcpSocketState::Listen {
                break;
            }
        }
        sent
    }

    #[test_case]
    fn poll_tx_gives_up_a_peer_that_answers_no_keepalive() {
        let (sock, _) = established_socket();
        let sent = sends_until_listen(&sock, TCP_KEEPALIVE_INTERVAL, 1);
        assert_eq!(sent, TCP_MAX_UNANSWERED);
    }

    #[test_case]
    fn poll_tx_gives_up_data_that_is_never_acked() {
        let (sock, _) = established_socket();
        sock.push_tx_bytes(b"hello");
        // The data goes out once, and then again every RTO.
        let sent = sends_until_listen(&sock, TCP_RTO, 1);
        assert_eq!(sent, 1 + TCP_MAX_UNANSWERED);
    }

    #[test_case]
    fn poll_tx_counts_only_what_the_peer_leaves_unanswered() {
        let (sock, client_seq) = established_socket();
        let step = TCP_KEEPALIVE_INTERVAL;
        let ack_from = |port| {
            build_client_segment(
                PEER_MAC,
                PEER_IP,
                port,
                OUR_MAC,
                OUR_IP,
                23,
                client_seq,
                Some(0),
                false,
                false,
                &[],
            )
        };
        // The peer answers after three probes, and we count from zero
        // again: three more probes do not end the connection.
        for i in 1..=6 {
            assert!(sock.poll_tx(OUR_MAC, OUR_IP, step * i).is_some());
            if i == 3 {
                sock.handle_rx(&ack_from(12345), OUR_MAC, OUR_IP, step * i);
            }
        }
        // What another client sends is not an answer of the peer.
        sock.handle_rx(&ack_from(OTHER_PORT), OUR_MAC, OUR_IP, step * 6);
        let sent = sends_until_listen(&sock, step, 7);
        assert_eq!(sent, TCP_MAX_UNANSWERED - 3);
    }

    #[test_case]
    fn poll_tx_does_not_take_our_own_pause_for_silence() {
        let (sock, _) = established_socket();
        // We did not run for a minute, as when a command kept the CPU
        // busy. The peer has left nothing unanswered in that time.
        let late = Duration::from_secs(60);
        assert!(sock.poll_tx(OUR_MAC, OUR_IP, late).is_some());
        assert_eq!(sock.state(), TcpSocketState::Established);
    }

    #[test_case]
    fn poll_tx_frees_a_socket_whose_handshake_was_not_completed() {
        let sock = TcpSocket::new_server(23);
        let syn_from = |port| {
            build_client_segment(
                PEER_MAC,
                PEER_IP,
                port,
                OUR_MAC,
                OUR_IP,
                23,
                5000,
                None,
                true,
                false,
                &[],
            )
        };
        // The ACK that completes the handshake never arrives.
        sock.handle_rx(&syn_from(12345), OUR_MAC, OUR_IP, Duration::ZERO);
        let sent = sends_until_listen(&sock, TCP_RTO, 1);
        assert_eq!(sent, TCP_MAX_UNANSWERED);
        // Now another client can connect.
        let syn = syn_from(OTHER_PORT);
        assert!(sock.handle_rx(&syn, OUR_MAC, OUR_IP, TCP_RTO * 9).is_some());
    }

    #[test_case]
    fn poll_tx_frees_a_socket_whose_fin_was_not_acked() {
        let (sock, client_seq) = established_socket();
        let fin = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq,
            Some(0),
            false,
            true,
            &[],
        );
        // Our FIN goes out again and again, but no ACK comes back.
        sock.handle_rx(&fin, OUR_MAC, OUR_IP, Duration::ZERO);
        let sent = sends_until_listen(&sock, TCP_RTO, 1);
        assert_eq!(sent, TCP_MAX_UNANSWERED);
    }

    #[test_case]
    fn handle_rx_rst_returns_to_listen() {
        let (sock, client_seq) = established_socket();
        // Build a RST segment from the peer.
        let rst = {
            let mut bytes = build_client_segment(
                PEER_MAC,
                PEER_IP,
                12345,
                OUR_MAC,
                OUR_IP,
                23,
                client_seq,
                Some(0),
                false,
                false,
                &[],
            );
            // Patch flags byte to set RST and clear ACK.
            let flags_off = size_of::<IpV4Packet>() + 13;
            bytes[flags_off] = 1 << 2; // RST only
            bytes
        };
        sock.handle_rx(&rst, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::Listen);
    }

    // An address and a port that are not the peer's.
    const OTHER_IP: IpV4Addr = IpV4Addr::new([10, 0, 2, 3]);
    const OTHER_PORT: u16 = 54321;

    #[test_case]
    fn handle_rx_ignores_others_during_the_handshake() {
        let sock = TcpSocket::new_server(23);
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            5000,
            None,
            true,
            false,
            &[],
        );
        let synack = sock
            .handle_rx(&syn, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let our_seq_plus_1 = parse_reply(&synack).seq_num().wrapping_add(1);
        // The ACK that would finish the handshake, but sent from another
        // address or another port.
        for (ip, port) in [(OTHER_IP, 12345), (PEER_IP, OTHER_PORT)] {
            let ack = build_client_segment(
                PEER_MAC,
                ip,
                port,
                OUR_MAC,
                OUR_IP,
                23,
                5001,
                Some(our_seq_plus_1),
                false,
                false,
                &[],
            );
            assert!(sock
                .handle_rx(&ack, OUR_MAC, OUR_IP, Duration::ZERO)
                .is_none());
            assert_eq!(sock.state(), TcpSocketState::SynReceived);
        }
    }

    #[test_case]
    fn handle_rx_ignores_data_from_others() {
        let (sock, client_seq) = established_socket();
        for (ip, port) in [(OTHER_IP, 12345), (PEER_IP, OTHER_PORT)] {
            let seg = build_client_segment(
                PEER_MAC,
                ip,
                port,
                OUR_MAC,
                OUR_IP,
                23,
                client_seq,
                Some(0),
                false,
                false,
                b"reboot\n",
            );
            // No ACK goes out, and no byte reaches the reader.
            assert!(sock
                .handle_rx(&seg, OUR_MAC, OUR_IP, Duration::ZERO)
                .is_none());
            assert!(sock.pop_rx_byte().is_none());
        }
    }

    #[test_case]
    fn handle_rx_ignores_rst_from_others() {
        let (sock, client_seq) = established_socket();
        for (ip, port) in [(OTHER_IP, 12345), (PEER_IP, OTHER_PORT)] {
            let mut rst = build_client_segment(
                PEER_MAC,
                ip,
                port,
                OUR_MAC,
                OUR_IP,
                23,
                client_seq,
                Some(0),
                false,
                false,
                &[],
            );
            let flags_off = size_of::<IpV4Packet>() + 13;
            rst[flags_off] = 1 << 2; // RST only
            sock.handle_rx(&rst, OUR_MAC, OUR_IP, Duration::ZERO);
            assert_eq!(sock.state(), TcpSocketState::Established);
        }
    }

    #[test_case]
    fn handle_rx_fin_to_lastack_then_close() {
        let (sock, client_seq) = established_socket();
        let fin = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq,
            Some(0),
            false,
            true,
            &[],
        );
        let reply = sock
            .handle_rx(&fin, OUR_MAC, OUR_IP, Duration::ZERO)
            .unwrap();
        let r = parse_reply(&reply);
        assert!(r.is_fin() && r.is_ack());
        assert_eq!(r.ack_num(), client_seq.wrapping_add(1));
        assert_eq!(sock.state(), TcpSocketState::LastAck);

        // An ACK that the client sent before our FIN reached it
        // acknowledges only what came before the FIN: we keep waiting.
        let early_ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq.wrapping_add(1),
            Some(r.seq_num()),
            false,
            false,
            &[],
        );
        sock.handle_rx(&early_ack, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::LastAck);

        // Client's final ACK closes us back to Listen.
        let our_seq = r.seq_num().wrapping_add(1);
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            23,
            client_seq.wrapping_add(1),
            Some(our_seq),
            false,
            false,
            &[],
        );
        sock.handle_rx(&ack, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::Listen);
    }

    // Complete the three-way handshake for `client_port` against
    // whichever socket in `socks` picks the SYN up.
    fn accept_client(socks: &[TcpSocket], client_port: u16) {
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            client_port,
            OUR_MAC,
            OUR_IP,
            23,
            5000,
            None,
            true,
            false,
            &[],
        );
        let synack =
            handle_frame_on(socks, &syn, OUR_MAC, OUR_IP, Duration::ZERO)
                .unwrap();
        let our_seq_plus_1 = parse_reply(&synack).seq_num().wrapping_add(1);
        let ack = build_client_segment(
            PEER_MAC,
            PEER_IP,
            client_port,
            OUR_MAC,
            OUR_IP,
            23,
            5001,
            Some(our_seq_plus_1),
            false,
            false,
            &[],
        );
        handle_frame_on(socks, &ack, OUR_MAC, OUR_IP, Duration::ZERO);
    }

    #[test_case]
    fn handle_frame_demuxes_two_clients() {
        let socks = [TcpSocket::new_server(23), TcpSocket::new_server(23)];
        accept_client(&socks, 1000);
        accept_client(&socks, 2000);
        assert_eq!(socks[0].state(), TcpSocketState::Established);
        assert_eq!(socks[1].state(), TcpSocketState::Established);

        // Data from each client lands in its own socket's rx queue.
        for (client_port, data) in [(1000, b"aa"), (2000, b"bb")] {
            let seg = build_client_segment(
                PEER_MAC,
                PEER_IP,
                client_port,
                OUR_MAC,
                OUR_IP,
                23,
                5001,
                Some(0),
                false,
                false,
                data,
            );
            handle_frame_on(&socks, &seg, OUR_MAC, OUR_IP, Duration::ZERO);
        }
        assert_eq!(socks[0].pop_rx_byte(), Some(b'a'));
        assert_eq!(socks[1].pop_rx_byte(), Some(b'b'));
    }

    #[test_case]
    fn handle_frame_ignores_syn_when_all_sockets_bound() {
        let socks = [TcpSocket::new_server(23)];
        accept_client(&socks, 1000);
        // Every slot is bound now; a SYN from a new peer gets no reply
        // and leaves the existing connection untouched.
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            2000,
            OUR_MAC,
            OUR_IP,
            23,
            7000,
            None,
            true,
            false,
            &[],
        );
        let reply =
            handle_frame_on(&socks, &syn, OUR_MAC, OUR_IP, Duration::ZERO);
        assert!(reply.is_none());
        assert_eq!(socks[0].state(), TcpSocketState::Established);
    }

    #[test_case]
    fn new_client_starts_closed_and_ignores_syn() {
        let sock = TcpSocket::new_client(49152);
        assert_eq!(sock.state(), TcpSocketState::Closed);
        // Unlike a server socket, a Closed socket doesn't accept a SYN.
        let syn = build_client_segment(
            PEER_MAC,
            PEER_IP,
            12345,
            OUR_MAC,
            OUR_IP,
            49152,
            5000,
            None,
            true,
            false,
            &[],
        );
        assert!(sock
            .handle_rx(&syn, OUR_MAC, OUR_IP, Duration::ZERO)
            .is_none());
        assert_eq!(sock.state(), TcpSocketState::Closed);
    }

    // Active open. The test plays the server on SERVER_PORT.
    const CLIENT_PORT: u16 = 49152;
    const SERVER_PORT: u16 = 80;

    fn from_server(
        seq: u32,
        ack: u32,
        syn: bool,
        fin: bool,
        data: &[u8],
    ) -> Vec<u8> {
        build_client_segment(
            PEER_MAC,
            PEER_IP,
            SERVER_PORT,
            OUR_MAC,
            OUR_IP,
            CLIENT_PORT,
            seq,
            Some(ack),
            syn,
            fin,
            data,
        )
    }

    fn connect_client() -> (TcpSocket, TcpPacket) {
        let sock = TcpSocket::new_client(CLIENT_PORT);
        let syn = sock.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            SERVER_PORT,
            Duration::ZERO,
        );
        (sock, parse_reply(&syn.unwrap()))
    }

    #[test_case]
    fn connect_sends_syn_and_enters_syn_sent() {
        let (sock, syn) = connect_client();
        assert!(syn.is_syn() && !syn.is_ack());
        assert_eq!(
            (syn.src_port(), syn.dst_port()),
            (CLIENT_PORT, SERVER_PORT)
        );
        assert_eq!(sock.state(), TcpSocketState::SynSent);
        // Neither a second connect nor a connect on a server socket works.
        let again = sock.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            80,
            Duration::ZERO,
        );
        assert!(again.is_err());
        let server = TcpSocket::new_server(23);
        let s = server.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            80,
            Duration::ZERO,
        );
        assert!(s.is_err());
    }

    #[test_case]
    fn handle_rx_syn_sent_to_established() {
        let (sock, syn) = connect_client();
        // A SYN+ACK that doesn't acknowledge our SYN is ignored.
        let bad = from_server(
            9000,
            syn.seq_num().wrapping_add(100),
            true,
            false,
            &[],
        );
        assert!(sock
            .handle_rx(&bad, OUR_MAC, OUR_IP, Duration::ZERO)
            .is_none());
        assert_eq!(sock.state(), TcpSocketState::SynSent);
        let synack =
            from_server(9000, syn.seq_num().wrapping_add(1), true, false, &[]);
        let reply = sock.handle_rx(&synack, OUR_MAC, OUR_IP, Duration::ZERO);
        // The third segment of the handshake: a bare ACK of the server's SYN.
        let r = parse_reply(&reply.unwrap());
        assert!(r.is_ack() && !r.is_syn() && !r.is_fin());
        assert_eq!(r.seq_num(), syn.seq_num().wrapping_add(1));
        assert_eq!(r.ack_num(), 9001);
        assert_eq!(sock.state(), TcpSocketState::Established);
    }

    #[test_case]
    fn handle_rx_ignores_syn_ack_from_others() {
        let (sock, syn) = connect_client();
        // A SYN+ACK that acknowledges our SYN, but sent from another
        // address or another port than the server we connected to.
        for (ip, port) in [(OTHER_IP, SERVER_PORT), (PEER_IP, OTHER_PORT)] {
            let synack = build_client_segment(
                PEER_MAC,
                ip,
                port,
                OUR_MAC,
                OUR_IP,
                CLIENT_PORT,
                9000,
                Some(syn.seq_num().wrapping_add(1)),
                true,
                false,
                &[],
            );
            assert!(sock
                .handle_rx(&synack, OUR_MAC, OUR_IP, Duration::ZERO)
                .is_none());
            assert_eq!(sock.state(), TcpSocketState::SynSent);
        }
    }

    #[test_case]
    fn handle_rx_rst_in_syn_sent_returns_to_closed() {
        let (sock, syn) = connect_client();
        let mut rst =
            from_server(0, syn.seq_num().wrapping_add(1), false, false, &[]);
        let flags_off = size_of::<IpV4Packet>() + 13;
        rst[flags_off] = (1 << 2) | (1 << 4); // RST+ACK: connection refused
        sock.handle_rx(&rst, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::Closed);
        // There was no connection yet for the peer to reset.
        assert!(!sock.was_reset_by_peer());
    }

    #[test_case]
    fn a_reset_by_the_peer_is_remembered_until_the_next_connection() {
        let (sock, syn) = connect_client();
        let our_seq = syn.seq_num().wrapping_add(1);
        let synack = from_server(9000, our_seq, true, false, &[]);
        sock.handle_rx(&synack, OUR_MAC, OUR_IP, Duration::ZERO);
        let data = from_server(9001, our_seq, false, false, b"hel");
        sock.handle_rx(&data, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::Established);
        assert!(!sock.was_reset_by_peer());
        // The peer gives up in the middle of its data.
        let mut rst = from_server(9004, our_seq, false, false, &[]);
        let flags_off = size_of::<IpV4Packet>() + 13;
        rst[flags_off] = (1 << 2) | (1 << 4); // RST+ACK
        sock.handle_rx(&rst, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::Closed);
        assert!(sock.was_reset_by_peer());
        // The next connection starts with nothing left of this one.
        let again = sock.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            SERVER_PORT,
            Duration::ZERO,
        );
        assert!(again.is_ok());
        assert!(!sock.was_reset_by_peer());
        assert!(sock.pop_rx_byte().is_none());
    }

    #[test_case]
    fn poll_tx_retransmits_syn_after_rto() {
        let (sock, syn) = connect_client();
        let early = TCP_RTO - Duration::from_millis(1);
        assert!(sock.poll_tx(OUR_MAC, OUR_IP, early).is_none());
        let resent =
            parse_reply(&sock.poll_tx(OUR_MAC, OUR_IP, TCP_RTO).unwrap());
        assert!(resent.is_syn() && !resent.is_ack());
        assert_eq!(resent.seq_num(), syn.seq_num());
    }

    #[test_case]
    fn client_sends_request_and_closes_after_peer_fin() {
        let (sock, syn) = connect_client();
        let our_seq = syn.seq_num().wrapping_add(1);
        let synack = from_server(9000, our_seq, true, false, &[]);
        sock.handle_rx(&synack, OUR_MAC, OUR_IP, Duration::ZERO);
        let request = b"GET / HTTP/1.1\r\n\r\n";
        sock.push_tx_bytes(request);
        let seg = parse_reply(
            &sock.poll_tx(OUR_MAC, OUR_IP, Duration::ZERO).unwrap(),
        );
        assert_eq!((seg.seq_num(), seg.ack_num()), (our_seq, 9001));
        // The server answers with data and FIN in one segment.
        let response = b"HTTP/1.1 200 OK\r\n\r\n";
        let acked = our_seq.wrapping_add(request.len() as u32);
        let fin = from_server(9001, acked, false, true, response);
        let reply = sock.handle_rx(&fin, OUR_MAC, OUR_IP, Duration::ZERO);
        let r = parse_reply(&reply.unwrap());
        assert!(r.is_fin() && r.is_ack());
        let last_seq = 9001 + response.len() as u32 + 1;
        let last_ack = from_server(
            last_seq,
            r.seq_num().wrapping_add(1),
            false,
            false,
            &[],
        );
        sock.handle_rx(&last_ack, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::Closed);
        // The response can still be read after the connection has closed.
        let received: Vec<u8> =
            core::iter::from_fn(|| sock.pop_rx_byte()).collect();
        assert_eq!(received.as_slice(), response);
    }

    #[test_case]
    fn connect_drops_bytes_left_from_the_previous_connection() {
        let (sock, syn) = connect_client();
        let our_seq = syn.seq_num().wrapping_add(1);
        let synack = from_server(9000, our_seq, true, false, &[]);
        sock.handle_rx(&synack, OUR_MAC, OUR_IP, Duration::ZERO);
        let fin = from_server(9001, our_seq, false, true, b"left over");
        let reply = sock.handle_rx(&fin, OUR_MAC, OUR_IP, Duration::ZERO);
        let r = parse_reply(&reply.unwrap());
        let last_ack =
            from_server(9011, r.seq_num().wrapping_add(1), false, false, &[]);
        sock.handle_rx(&last_ack, OUR_MAC, OUR_IP, Duration::ZERO);
        assert_eq!(sock.state(), TcpSocketState::Closed);
        let again = sock.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            SERVER_PORT,
            Duration::ZERO,
        );
        assert!(again.is_ok());
        assert!(sock.pop_rx_byte().is_none());
    }

    #[test_case]
    fn a_connection_that_timed_out_is_told_from_one_that_was_closed() {
        let (sock, syn) = connect_client();
        let our_seq = syn.seq_num().wrapping_add(1);
        let synack = from_server(9000, our_seq, true, false, &[]);
        sock.handle_rx(&synack, OUR_MAC, OUR_IP, Duration::ZERO);
        let data = from_server(9001, our_seq, false, false, b"half");
        sock.handle_rx(&data, OUR_MAC, OUR_IP, Duration::ZERO);
        assert!(!sock.was_timed_out());
        // The server sends nothing more, not even a FIN, and leaves
        // our keepalive probes without an answer.
        for i in 1..=TCP_MAX_UNANSWERED + 1 {
            sock.poll_tx(OUR_MAC, OUR_IP, TCP_KEEPALIVE_INTERVAL * i);
        }
        assert_eq!(sock.state(), TcpSocketState::Closed);
        assert!(sock.was_timed_out());
        // What has arrived can still be read, and the next connection
        // starts without the mark.
        assert_eq!(sock.pop_rx_byte(), Some(b'h'));
        let again = sock.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            SERVER_PORT,
            Duration::ZERO,
        );
        assert!(again.is_ok() && !sock.was_timed_out());
    }

    #[test_case]
    fn client_connects_from_a_new_port_each_time() {
        let (sock, first) = connect_client();
        assert_eq!(first.src_port(), CLIENT_PORT);
        sock.abort();
        // A late segment of the connection that is over finds no one.
        let late = from_server(9000, 0, true, false, &[]);
        assert!(sock
            .handle_rx(&late, OUR_MAC, OUR_IP, Duration::ZERO)
            .is_none());
        let second = sock.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            SERVER_PORT,
            Duration::ZERO,
        );
        let second = parse_reply(&second.unwrap());
        assert_eq!(second.src_port(), CLIENT_PORT + 1);
        // After the last port of the range comes the first one again.
        let last = TcpSocket::new_client(u16::MAX);
        last.abort();
        assert_eq!(last.local_port(), FIRST_DYNAMIC_PORT);
        // A server keeps listening on the same port.
        let server = TcpSocket::new_server(23);
        server.abort();
        assert_eq!(server.local_port(), 23);
    }

    #[test_case]
    fn abort_returns_to_closed_so_the_socket_can_connect_again() {
        let (sock, _) = connect_client();
        assert_eq!(sock.state(), TcpSocketState::SynSent);
        sock.abort();
        assert_eq!(sock.state(), TcpSocketState::Closed);
        // Nothing is retransmitted for the connection we gave up on.
        assert!(sock.poll_tx(OUR_MAC, OUR_IP, TCP_RTO).is_none());
        let again = sock.connect(
            OUR_MAC,
            OUR_IP,
            PEER_MAC,
            PEER_IP,
            SERVER_PORT,
            Duration::ZERO,
        );
        assert!(again.is_ok());
    }

    #[test_case]
    fn tcp_segment_checksum_self_check() {
        // Build a SYN segment by hand with the csum field zeroed,
        // compute the checksum, then verify the standard self-check:
        // re-summing segment+pseudo-header with the csum field filled
        // in yields 0x0000.
        let src = IpV4Addr::new([10, 0, 2, 2]);
        let dst = IpV4Addr::new([10, 0, 2, 15]);
        let mut seg = vec![0u8; 20];
        // src_port=12345, dst_port=23
        seg[0..2].copy_from_slice(&12345u16.to_be_bytes());
        seg[2..4].copy_from_slice(&23u16.to_be_bytes());
        // seq=0xDEADBEEF, ack=0
        seg[4..8].copy_from_slice(&0xDEADBEEFu32.to_be_bytes());
        // Data Offset = 5 (=> 20 bytes), no flags except SYN.
        seg[12] = 5 << 4;
        seg[13] = 1 << 1; // SYN
                          // Window = 0xFFFF.
        seg[14..16].copy_from_slice(&0xFFFFu16.to_be_bytes());
        // csum (16..18) = 0, urgent (18..20) = 0.

        let csum = tcp_segment_checksum(&seg, src, dst);
        seg[16..18].copy_from_slice(&csum.bytes());

        let mut g = InternetChecksumGenerator::new();
        g.feed(&seg);
        g.feed(&src.bytes());
        g.feed(&dst.bytes());
        g.feed(&[0x00, 0x06]);
        g.feed(&(seg.len() as u16).to_be_bytes());
        assert_eq!(g.checksum(), InternetChecksum::default());
    }
}
