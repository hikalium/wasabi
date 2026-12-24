use crate::app::args_region;
use crate::app::block_on_with_tasks;
use crate::app::exit_current_app;
use crate::app::yield_to_os;
use crate::error;
use crate::graphics::draw_point;
use crate::gui::GLOBAL_VRAM;
use crate::input::KeyInput;
use crate::input::MouseEvent;
use crate::input::GLOBAL_INPUT_MANAGER;
use crate::ip::IpV4Addr;
use crate::keyboard::KeyEvent;
use crate::net::lookup_host;
use crate::net::tcp_abort;
use crate::net::tcp_connect;
use crate::net::tcp_read;
use crate::net::tcp_write;
use crate::print;
use crate::result::Result;
use crate::x86::is_user_range;
use crate::x86::AppExit;
use core::mem::size_of;
use core::slice;
use core::str;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering;

// An app puts one of these numbers into RDX and runs SYSCALL. The
// arguments are in RSI, RDI, R8, R9 and R10, and the result comes
// back in RAX.
pub const SYSCALL_EXIT: u64 = 0;
pub const SYSCALL_PRINT: u64 = 1;
pub const SYSCALL_DRAW_POINT: u64 = 2;
pub const SYSCALL_NOOP: u64 = 3;
pub const SYSCALL_READ_KEY: u64 = 4;
pub const SYSCALL_GET_MOUSE_EVENT: u64 = 5;
pub const SYSCALL_GET_ARGS_REGION: u64 = 6;
pub const SYSCALL_NSLOOKUP: u64 = 7;
pub const SYSCALL_TCP_CONNECT: u64 = 8;
pub const SYSCALL_TCP_WRITE: u64 = 9;
pub const SYSCALL_TCP_READ: u64 = 10;

// What a system call returns when it fails. No system call returns
// this on success.
const FAILED: u64 = u64::MAX;

/// The `len` bytes at `ptr` in the memory of the app. An app can pass
/// any number as a pointer, so this refuses a range that the app
/// itself could not use: otherwise the app could make the OS read
/// the memory of the OS on its behalf.
fn user_slice<'a>(ptr: u64, len: u64) -> Result<&'a [u8]> {
    if len == 0 {
        // There is no byte to read, so the pointer may be anything,
        // also null, which a slice must not have.
        return Ok(&[]);
    }
    if !is_user_range(ptr, len) {
        return Err("Not in the memory of the app");
    }
    Ok(unsafe { slice::from_raw_parts(ptr as *const u8, len as usize) })
}

/// The same as user_slice(), for memory that the OS writes to.
fn user_slice_mut<'a>(ptr: u64, len: u64) -> Result<&'a mut [u8]> {
    if !is_user_range(ptr, len) {
        return Err("Not in the memory of the app");
    }
    Ok(unsafe { slice::from_raw_parts_mut(ptr as *mut u8, len as usize) })
}

fn sys_exit(args: &[u64; 5]) -> ! {
    exit_current_app(AppExit::Exited(args[0] as i64))
}

/// Prints the string of args[1] bytes at args[0].
fn sys_print(args: &[u64; 5]) -> Result<u64> {
    let s = user_slice(args[0], args[1])?;
    let s = str::from_utf8(s).or(Err("Not a string in UTF-8"))?;
    print!("{s}");
    Ok(0)
}

/// Draws a point of the color args[2] (0xRRGGBB) at the pixel
/// (args[0], args[1]) of the screen. Returns 0, or 1 when the pixel
/// is out of the screen.
fn sys_draw_point(args: &[u64; 5]) -> Result<u64> {
    let (x, y, color) = (args[0] as i64, args[1] as i64, args[2] as u32);
    let mut screen = GLOBAL_VRAM.lock();
    Ok(draw_point(&mut *screen, color, x, y).is_err() as u64)
}

/// Does nothing and returns 0. An app can tell with this whether a
/// system call gets to the OS and back, and how long that takes,
/// without anything else happening.
fn sys_noop(_args: &[u64; 5]) -> Result<u64> {
    Ok(0)
}

/// Returns a character that was typed, or 0 when there is none yet.
/// An app that waits for a key calls this again and again, so the
/// app gives the CPU to the OS here: the tasks of the OS, which read
/// the keyboard, do not run while the app does, and no key would
/// ever arrive.
fn sys_read_key(_args: &[u64; 5]) -> Result<u64> {
    yield_to_os();
    while let Some(k) = GLOBAL_INPUT_MANAGER.pop_key_input() {
        match k {
            KeyInput::Down(KeyEvent::Char(c)) => return Ok(c as u64),
            KeyInput::Down(KeyEvent::Enter) => return Ok('\n' as u64),
            _ => {}
        }
    }
    Ok(0)
}

/// Writes the oldest mouse event that the app has not taken yet,
/// which says where the mouse is and which buttons are down, to the
/// MouseEvent at args[0], and returns 0. When there is no such
/// event, writes nothing and returns 1. Like read_key, this gives
/// the CPU to the OS first, whose tasks read the mouse.
fn sys_get_mouse_event(args: &[u64; 5]) -> Result<u64> {
    if !is_user_range(args[0], size_of::<MouseEvent>() as u64) {
        return Err("Not in the memory of the app");
    }
    yield_to_os();
    let Some(event) = GLOBAL_INPUT_MANAGER.pop_app_mouse_event() else {
        return Ok(1);
    };
    // The app decides the address, so it may not be aligned.
    unsafe { (args[0] as *mut MouseEvent).write_unaligned(event) }
    Ok(0)
}

/// Returns the address of the arguments of the app: the bytes that
/// serialize_args() has made, in memory that the app can read. The
/// app can tell how many bytes there are from the first 8 of them.
fn sys_get_args_region(_args: &[u64; 5]) -> Result<u64> {
    Ok(args_region())
}

/// Looks up the host of args[1] bytes at args[0], which is a name
/// such as "example.com" or an address such as "10.0.2.15". Writes
/// its IPv4 addresses, 4 bytes each, to the array at args[2] that
/// has room for args[3] addresses, and returns how many it has
/// written. Fails when no address is found. The answer of the DNS
/// server comes in through the tasks of the OS, so they run while
/// this waits.
fn sys_nslookup(args: &[u64; 5]) -> Result<u64> {
    const ADDR_SIZE: usize = 4;
    let host = user_slice(args[0], args[1])?;
    let host = str::from_utf8(host).or(Err("Not a string in UTF-8"))?;
    let result_len = args[3]
        .checked_mul(ADDR_SIZE as u64)
        .ok_or("Too many addresses")?;
    let result = user_slice_mut(args[2], result_len)?;
    let addrs = block_on_with_tasks(lookup_host(host))?;
    let mut count = 0;
    for (dst, addr) in result.chunks_exact_mut(ADDR_SIZE).zip(addrs) {
        dst.copy_from_slice(&addr.bytes());
        count += 1;
    }
    Ok(count)
}

// The handle that tells an app which TCP connection is its own. The
// OS has one client socket, which carries one connection at a time,
// so only the connection that was opened last has a handle. Adding 1
// here is how the handle that an app holds stops being that one.
static TCP_HANDLE: AtomicU64 = AtomicU64::new(0);
// Whether the connection of the client socket is one that an app has
// opened. The OS uses the same socket for itself, as the curl command
// does, and an app must not touch a connection that is not its own.
static TCP_OPENED_BY_APP: AtomicBool = AtomicBool::new(false);

fn check_tcp_handle(handle: u64) -> Result<()> {
    let opened = TCP_OPENED_BY_APP.load(Ordering::SeqCst);
    if !opened || handle != TCP_HANDLE.load(Ordering::SeqCst) {
        return Err("No such TCP connection");
    }
    Ok(())
}

/// Gives up the TCP connection that an app has opened, if any. An app
/// has no system call to close a connection, so the OS does this
/// when the app opens the next one, and when the app ends.
pub fn close_tcp_connection() {
    TCP_HANDLE.fetch_add(1, Ordering::SeqCst);
    if TCP_OPENED_BY_APP.swap(false, Ordering::SeqCst) {
        tcp_abort();
    }
}

/// Opens a TCP connection to the port args[1] of the IPv4 address
/// args[0]. The address is a number of 32 bits with the first of its
/// four parts on top: 0x0A00020F for 10.0.2.15. Returns the handle
/// to pass to tcp_write and tcp_read.
fn sys_tcp_connect(args: &[u64; 5]) -> Result<u64> {
    let addr = u32::try_from(args[0]).or(Err("Not an IPv4 address"))?;
    let addr = IpV4Addr::new(addr.to_be_bytes());
    let port = u16::try_from(args[1]).or(Err("Not a port number"))?;
    close_tcp_connection();
    block_on_with_tasks(tcp_connect(addr, port))?;
    TCP_OPENED_BY_APP.store(true, Ordering::SeqCst);
    Ok(TCP_HANDLE.load(Ordering::SeqCst))
}

/// Sends the args[2] bytes at args[1] over the connection of the
/// handle args[0], and returns how many bytes were sent.
fn sys_tcp_write(args: &[u64; 5]) -> Result<u64> {
    check_tcp_handle(args[0])?;
    let data = user_slice(args[1], args[2])?;
    Ok(block_on_with_tasks(tcp_write(data))? as u64)
}

/// Moves the bytes that have arrived on the connection of the handle
/// args[0] to the buffer of args[2] bytes at args[1], and returns how
/// many they are. Waits until there is a byte, and returns 0 after
/// the peer has closed the connection and every byte has been read.
fn sys_tcp_read(args: &[u64; 5]) -> Result<u64> {
    check_tcp_handle(args[0])?;
    let buf = user_slice_mut(args[1], args[2])?;
    Ok(block_on_with_tasks(tcp_read(buf))? as u64)
}

pub fn handle_syscall(op: u64, args: &[u64; 5]) -> u64 {
    let result = match op {
        SYSCALL_EXIT => sys_exit(args),
        SYSCALL_PRINT => sys_print(args),
        SYSCALL_DRAW_POINT => sys_draw_point(args),
        SYSCALL_NOOP => sys_noop(args),
        SYSCALL_READ_KEY => sys_read_key(args),
        SYSCALL_GET_MOUSE_EVENT => sys_get_mouse_event(args),
        SYSCALL_GET_ARGS_REGION => sys_get_args_region(args),
        SYSCALL_NSLOOKUP => sys_nslookup(args),
        SYSCALL_TCP_CONNECT => sys_tcp_connect(args),
        SYSCALL_TCP_WRITE => sys_tcp_write(args),
        SYSCALL_TCP_READ => sys_tcp_read(args),
        _ => Err("No such system call"),
    };
    result.unwrap_or_else(|e| {
        error!("syscall {op}: {e}");
        FAILED
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppPages;
    use crate::app::LoadedApp;
    use crate::eth::EthernetAddr;
    use crate::fs::find_root_file;
    use crate::input::MouseButtonState;
    use crate::input::PointerPosition;
    use crate::tcp::TcpSocket;
    use crate::tcp::TcpSocketState;
    use crate::tcp::TCP_CLIENT_SOCKET;
    use core::time::Duration;

    #[test_case]
    fn noop_returns_zero_and_unknown_numbers_fail() {
        assert_eq!(handle_syscall(SYSCALL_NOOP, &[0; 5]), 0);
        assert_eq!(handle_syscall(SYSCALL_NOOP, &[u64::MAX; 5]), 0);
        assert_eq!(handle_syscall(0xffff, &[0; 5]), FAILED);
    }
    #[test_case]
    fn get_mouse_event_gives_every_press_and_release_in_order() {
        let pages = AppPages::alloc(1).expect("alloc failed");
        let ptr = pages.start() as *mut MouseEvent;
        let args = [pages.start(), 0, 0, 0, 0];
        let read = || unsafe { ptr.read() };
        let push = |x, y, l| {
            let event = MouseEvent {
                button: MouseButtonState::from_lrc(l, false, false),
                position: PointerPosition::from_xy(x, y),
            };
            GLOBAL_INPUT_MANAGER.push_app_mouse_event(event);
            event
        };
        GLOBAL_INPUT_MANAGER.clear_app_mouse_events();
        let moved = push(123, 45, false);
        assert_eq!(sys_get_mouse_event(&args), Ok(0));
        assert_eq!(read(), moved);
        // There is no event left, so nothing is written.
        unsafe { ptr.write(MouseEvent::default()) }
        assert_eq!(sys_get_mouse_event(&args), Ok(1));
        assert_eq!(read(), MouseEvent::default());
        // The mouse moves, and the button goes down and up, before
        // the app looks again. The app still gets where the button
        // went down and where it went up. Of the places that the
        // pointer passed with the same buttons, it gets the last.
        let first_move = push(1, 1, false);
        push(2, 2, false);
        let last_move = push(3, 3, false);
        let pressed = push(3, 3, true);
        push(4, 4, true);
        let dragged = push(5, 5, true);
        let released = push(5, 5, false);
        for expected in [first_move, last_move, pressed, dragged, released] {
            assert_eq!(sys_get_mouse_event(&args), Ok(0));
            assert_eq!(read(), expected);
        }
        assert_eq!(sys_get_mouse_event(&args), Ok(1));
        // An address in the memory of the OS, and one that leaves
        // the pages of the app halfway
        static mut OS_DATA: MouseEvent = MouseEvent {
            button: MouseButtonState::from_lrc(false, false, false),
            position: PointerPosition::from_xy(0, 0),
        };
        let kept = push(6, 6, false);
        let os_data = unsafe { core::ptr::addr_of!(OS_DATA) } as u64;
        assert!(sys_get_mouse_event(&[os_data, 0, 0, 0, 0]).is_err());
        assert!(sys_get_mouse_event(&[pages.end() - 8, 0, 0, 0, 0]).is_err());
        // A call that fails does not take the event away.
        assert_eq!(sys_get_mouse_event(&args), Ok(0));
        assert_eq!(read(), kept);
    }

    #[test_case]
    fn nslookup_writes_the_addresses_to_the_memory_of_the_app() {
        // The host is at the start of the pages, and the array for
        // the result is 16 bytes after it.
        const RESULT: usize = 16;
        let mut pages = AppPages::alloc(1).expect("alloc failed");
        let host = b"10.0.2.100";
        pages.as_mut_slice()[..host.len()].copy_from_slice(host);
        let (start, len) = (pages.start(), host.len() as u64);
        let result = start + RESULT as u64;
        assert_eq!(sys_nslookup(&[start, len, result, 2, 0]), Ok(1));
        assert_eq!(
            pages.as_slice()[RESULT..RESULT + 8],
            [10, 0, 2, 100, 0, 0, 0, 0]
        );
        // With no room for an address, nothing is written.
        pages.as_mut_slice()[RESULT..RESULT + 4].fill(0);
        assert_eq!(sys_nslookup(&[start, len, result, 0, 0]), Ok(0));
        assert_eq!(pages.as_slice()[RESULT..RESULT + 4], [0; 4]);
        // "10.0.2" is not an address but a name, and there is no NIC
        // in the unit tests to ask a DNS server through.
        assert!(sys_nslookup(&[start, len - 4, result, 2, 0]).is_err());
        // A host in the memory of the OS
        static OS_DATA: [u8; 8] = *b"10.0.2.1";
        let os_data = OS_DATA.as_ptr() as u64;
        assert!(sys_nslookup(&[os_data, 8, result, 2, 0]).is_err());
        // An array that leaves the pages of the app halfway, one in
        // the memory of the OS, and one that is too large to be true
        let end = pages.end();
        assert!(sys_nslookup(&[start, len, end - 4, 2, 0]).is_err());
        assert!(sys_nslookup(&[start, len, os_data, 2, 0]).is_err());
        assert!(sys_nslookup(&[start, len, result, u64::MAX, 0]).is_err());
        assert_eq!(sys_nslookup(&[start, len, end - 4, 1, 0]), Ok(1));
    }
    #[test_case]
    fn tcp_connect_fails_without_a_network() {
        // 10.0.2.100 as 32 bits
        const ADDR: u64 = 0x0a00_0264;
        let handle = TCP_HANDLE.load(Ordering::SeqCst);
        // There is no NIC in the unit tests to connect through.
        assert!(sys_tcp_connect(&[ADDR, 80, 0, 0, 0]).is_err());
        // The handle of the connection before is gone all the same.
        assert!(check_tcp_handle(handle).is_err());
        assert!(sys_tcp_connect(&[ADDR, 0x1_0000, 0, 0, 0]).is_err());
        assert!(sys_tcp_connect(&[1 << 32, 80, 0, 0, 0]).is_err());
    }

    /// Connects the client socket of the OS to `server`, a socket of
    /// the test that plays the peer, by passing the frames of the
    /// handshake between them. Returns the handle for the connection.
    fn connect_client_socket_to(server: &TcpSocket, port: u16) -> u64 {
        const NOW: Duration = Duration::ZERO;
        let client = &TCP_CLIENT_SOCKET;
        let mac = EthernetAddr::zero();
        let ip = IpV4Addr::new([127, 0, 0, 1]);
        close_tcp_connection();
        let syn = client.connect(mac, ip, mac, ip, port, NOW).unwrap();
        let syn_ack = server.handle_rx(&syn, mac, ip, NOW).unwrap();
        let ack = client.handle_rx(&syn_ack, mac, ip, NOW).unwrap();
        assert!(server.handle_rx(&ack, mac, ip, NOW).is_none());
        assert_eq!(client.state(), TcpSocketState::Established);
        TCP_OPENED_BY_APP.store(true, Ordering::SeqCst);
        TCP_HANDLE.load(Ordering::SeqCst)
    }

    #[test_case]
    fn tcp_read_moves_what_has_arrived_to_the_memory_of_the_app() {
        const PORT: u16 = 80;
        const NOW: Duration = Duration::ZERO;
        let server = TcpSocket::new_server(PORT);
        let handle = connect_client_socket_to(&server, PORT);
        let mac = EthernetAddr::zero();
        let ip = IpV4Addr::new([127, 0, 0, 1]);
        server.push_tx_bytes(b"hello");
        let data = server.poll_tx(mac, ip, NOW).unwrap();
        TCP_CLIENT_SOCKET.handle_rx(&data, mac, ip, NOW);
        // The buffer is smaller than what has arrived, so it takes
        // two calls to read everything.
        let pages = AppPages::alloc(1).expect("alloc failed");
        let buf = pages.start();
        assert_eq!(sys_tcp_read(&[handle, buf, 3, 0, 0]), Ok(3));
        assert_eq!(pages.as_slice()[..4], *b"hel\0");
        // A handle of another connection, and buffers that are not
        // in the memory of the app, take nothing.
        assert!(sys_tcp_read(&[handle + 1, buf, 3, 0, 0]).is_err());
        assert!(sys_tcp_read(&[handle, 0, 3, 0, 0]).is_err());
        assert!(sys_tcp_read(&[handle, pages.end() - 2, 3, 0, 0]).is_err());
        assert_eq!(sys_tcp_read(&[handle, buf, 3, 0, 0]), Ok(2));
        assert_eq!(pages.as_slice()[..2], *b"lo");
        // After the connection is given up, its handle is of no use.
        close_tcp_connection();
        assert_eq!(TCP_CLIENT_SOCKET.state(), TcpSocketState::Closed);
        assert!(sys_tcp_read(&[handle, buf, 3, 0, 0]).is_err());
    }

    #[test_case]
    fn tcp_write_checks_the_handle_and_the_buffer() {
        const PORT: u16 = 80;
        let server = TcpSocket::new_server(PORT);
        let handle = connect_client_socket_to(&server, PORT);
        let pages = AppPages::alloc(1).expect("alloc failed");
        let buf = pages.start();
        assert!(sys_tcp_write(&[handle + 1, buf, 4, 0, 0]).is_err());
        static OS_DATA: [u8; 4] = *b"OS!\n";
        let os_data = OS_DATA.as_ptr() as u64;
        assert!(sys_tcp_write(&[handle, os_data, 4, 0, 0]).is_err());
        assert!(sys_tcp_write(&[handle, pages.end() - 2, 4, 0, 0]).is_err());
        // Nothing of the above has been put into the socket.
        assert_eq!(TCP_CLIENT_SOCKET.tx_pending(), 0);
        // Without a connection, there is nowhere to send to.
        close_tcp_connection();
        let handle = TCP_HANDLE.load(Ordering::SeqCst);
        assert!(sys_tcp_write(&[handle, buf, 4, 0, 0]).is_err());
    }

    /// Runs an app that does not use the network to its end.
    fn run_an_app() {
        let file = find_root_file("retcode").expect("retcode is there");
        let app = LoadedApp::load(file.data()).expect("load failed");
        assert_eq!(app.run(), Ok(AppExit::Exited(-42)));
    }

    #[test_case]
    fn the_connection_of_an_app_is_given_up_when_the_app_ends() {
        const PORT: u16 = 80;
        let server = TcpSocket::new_server(PORT);
        let handle = connect_client_socket_to(&server, PORT);
        // The connection is still open when the app ends.
        run_an_app();
        assert_eq!(TCP_CLIENT_SOCKET.state(), TcpSocketState::Closed);
        assert!(check_tcp_handle(handle).is_err());
    }

    #[test_case]
    fn an_app_cannot_use_or_close_a_connection_of_the_os() {
        const PORT: u16 = 80;
        let server = TcpSocket::new_server(PORT);
        let handle = connect_client_socket_to(&server, PORT);
        // From here on, the connection is one that the OS has opened
        // for itself.
        TCP_OPENED_BY_APP.store(false, Ordering::SeqCst);
        let pages = AppPages::alloc(1).expect("alloc failed");
        let buf = pages.start();
        assert!(sys_tcp_write(&[handle, buf, 4, 0, 0]).is_err());
        assert!(sys_tcp_read(&[handle, buf, 4, 0, 0]).is_err());
        assert_eq!(TCP_CLIENT_SOCKET.tx_pending(), 0);
        // An app that ends does not take the connection away.
        run_an_app();
        assert_eq!(TCP_CLIENT_SOCKET.state(), TcpSocketState::Established);
        TCP_CLIENT_SOCKET.abort();
    }
}
