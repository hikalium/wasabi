//! What the tests that use the mouse share: a way to move the mouse
//! of QEMU and to press its button from inside the OS.
//!
//! The mouse is not faked inside the OS: the tests ask QEMU to move
//! the pointer of its USB tablet, so the positions come to the OS the
//! same way as when a person moves the mouse over the window of QEMU.
//! To ask QEMU, they talk QMP, the QEMU Machine Protocol, over TCP.
//! `scripts/launch_qemu.sh` makes QEMU listen for it on a port of the
//! host, which the OS reaches at the address of the gateway.
extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;
use wasabi::executor::sleep;
use wasabi::gui::global_vram_resolutions;
use wasabi::hpet::global_timestamp;
use wasabi::input::GLOBAL_INPUT_MANAGER;
use wasabi::ip::IpV4Addr;
use wasabi::net;
use wasabi::nic;
use wasabi::println;
use wasabi::result::Result;
use wasabi::tcp::TcpSocketState;
use wasabi::tcp::TCP_CLIENT_SOCKET;

/// QEMU hands a connection to the gateway over to the host itself.
const QMP_SERVER: IpV4Addr = IpV4Addr::new([10, 0, 2, 2]);
const QMP_PORT: u16 = 2346;
/// The largest value of an axis of the pointer in QMP. QEMU hands the
/// value to the USB tablet as it is, and the tablet driver of the OS
/// maps 0..=ABS_MAX to the pixels 0..=(width - 1).
const ABS_MAX: i64 = 0x7fff;
/// How long to wait for one step, such as DHCP to hand us an IP, a
/// reply of QEMU, or a move of the mouse to arrive.
const STEP_WAIT: Duration = Duration::from_secs(10);

/// Waits until `done` returns true, and fails with `what` when that
/// takes too long.
pub async fn wait_until(
    done: impl Fn() -> bool,
    what: &'static str,
) -> Result<()> {
    let deadline = global_timestamp() + STEP_WAIT;
    while !done() {
        if global_timestamp() >= deadline {
            return Err(what);
        }
        sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// Opens the TCP connection to QEMU and starts a QMP session on it.
pub async fn connect_qmp() -> Result<()> {
    wait_until(nic::has_ip, "DHCP timeout").await?;
    let sock = &TCP_CLIENT_SOCKET;
    let our_mac = nic::our_mac().ok_or("no MAC address")?;
    let server_mac = net::next_hop_mac(our_mac, QMP_SERVER).await?;
    let syn = sock.connect(
        our_mac,
        nic::our_ip(),
        server_mac,
        QMP_SERVER,
        QMP_PORT,
        global_timestamp(),
    )?;
    nic::enqueue_tx_frame(syn);
    wait_until(
        || sock.state() != TcpSocketState::SynSent,
        "timeout while connecting to QMP",
    )
    .await?;
    if sock.state() != TcpSocketState::Established {
        return Err("QEMU refused the QMP connection");
    }
    // QEMU takes no other command before this one.
    qmp_command(r#"{"execute":"qmp_capabilities"}"#).await
}

/// Sends one QMP command and waits for its reply. Every message of
/// QEMU is one line of JSON: {"return": ...} when the command worked
/// and {"error": ...} when it did not. Other lines are the greeting
/// and the events of QEMU, which the tests have no use for.
async fn qmp_command(command: &str) -> Result<()> {
    let sock = &TCP_CLIENT_SOCKET;
    sock.push_tx_bytes(command.as_bytes());
    sock.push_tx_bytes(b"\n");
    let deadline = global_timestamp() + STEP_WAIT;
    let mut line = Vec::new();
    loop {
        while let Some(byte) = sock.pop_rx_byte() {
            if byte != b'\n' {
                line.push(byte);
                continue;
            }
            let reply = String::from_utf8_lossy(&line);
            if reply.starts_with(r#"{"return""#) {
                return Ok(());
            }
            if reply.starts_with(r#"{"error""#) {
                println!("QMP: {command} -> {reply}");
                return Err("QMP command failed");
            }
            line.clear();
        }
        if global_timestamp() >= deadline {
            return Err("timeout while waiting for a QMP reply");
        }
        sleep(Duration::from_millis(10)).await;
    }
}

/// Sends the events of the mouse or the keyboard that `events`
/// describes in JSON to the devices of QEMU.
async fn send_input_events(events: &str) -> Result<()> {
    qmp_command(&format!(
        r#"{{"execute":"input-send-event",
            "arguments":{{"events":[{events}]}}}}"#
    ))
    .await
}

/// The value of an axis that the tablet driver maps to the pixel `at`
/// of a screen `size` pixels long: the smallest value v for which
/// v * (size - 1) / ABS_MAX, rounded down, is `at`.
fn abs_value(at: i64, size: i64) -> i64 {
    (at * ABS_MAX + size - 2) / (size - 1)
}

/// Moves the mouse of QEMU to the pixel (x, y), and waits until the OS
/// has seen it there.
pub async fn move_mouse((x, y): (i64, i64)) -> Result<()> {
    let (w, h) = global_vram_resolutions();
    let (x_value, y_value) = (abs_value(x, w), abs_value(y, h));
    send_input_events(&format!(
        r#"{{"type":"abs","data":{{"axis":"x","value":{x_value}}}}},
           {{"type":"abs","data":{{"axis":"y","value":{y_value}}}}}"#
    ))
    .await?;
    wait_until(
        || {
            let at = GLOBAL_INPUT_MANAGER.current_mouse_state().position;
            (at.x, at.y) == (x, y)
        },
        "the mouse did not come to where QEMU has moved it",
    )
    .await
}

/// Presses or releases the left button of the mouse of QEMU, and waits
/// until the OS has seen that.
pub async fn set_left_button(down: bool) -> Result<()> {
    send_input_events(&format!(
        r#"{{"type":"btn","data":{{"down":{down},"button":"left"}}}}"#
    ))
    .await?;
    wait_until(
        || GLOBAL_INPUT_MANAGER.current_mouse_state().button.l() == down,
        "the button did not change as QEMU was told",
    )
    .await
}
