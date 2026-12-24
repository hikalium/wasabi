//! What WasabiOS offers to an app, as a trait. The apps call these
//! functions on `Api`, which is `wasabi::Api` on WasabiOS and
//! `host::Api` on the machine that builds the apps.

pub const MOUSE_BUTTON_L: u64 = 1 << 0;
pub const MOUSE_BUTTON_C: u64 = 1 << 1;
pub const MOUSE_BUTTON_R: u64 = 1 << 2;

/// Which buttons of the mouse are down.
#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct MouseButtonState(u64);
impl MouseButtonState {
    pub fn l(self) -> bool {
        self.0 & MOUSE_BUTTON_L != 0
    }
    pub fn c(self) -> bool {
        self.0 & MOUSE_BUTTON_C != 0
    }
    pub fn r(self) -> bool {
        self.0 & MOUSE_BUTTON_R != 0
    }
}

/// Where the mouse is, in pixels from the top left of the screen.
#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct PointerPosition {
    pub x: i64,
    pub y: i64,
}

/// The state of the mouse, laid out as the OS writes it.
#[repr(C)]
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct MouseEvent {
    pub button: MouseButtonState,
    pub position: PointerPosition,
}

/// An IPv4 address as the OS takes and gives it: its four parts in
/// the order they are written.
pub type RawIpV4Addr = [u8; 4];

/// The system calls, as functions. A function that is left as it is
/// here stops the app: the implementation does not have it.
pub trait SystemApi {
    /// Ends the app with `code`.
    fn exit(_code: u64) -> ! {
        unimplemented!()
    }
    /// Writes `s` to the console.
    fn write_string(_s: &str) -> u64 {
        unimplemented!()
    }
    /// Draws a point of `color` (0xRRGGBB) at (x, y) of the screen.
    /// Returns 0 when the point is on the screen.
    fn draw_point(_x: i64, _y: i64, _color: u32) -> u64 {
        unimplemented!()
    }
    /// Does nothing but go to the OS and back. Returns 0.
    fn noop() -> u64 {
        unimplemented!()
    }
    /// Returns a character that was typed, or None when there is
    /// none yet. The OS does its own work in the meantime.
    fn read_key() -> Option<char> {
        unimplemented!()
    }
    /// Returns the oldest mouse event that the app has not taken
    /// yet, or None when there is none. An event says where the
    /// mouse is and which buttons are down. The OS does its own work
    /// in the meantime.
    fn get_mouse_cursor_info() -> Option<MouseEvent> {
        unimplemented!()
    }
    /// Returns the bytes that the OS has laid out for the arguments
    /// of the app, or None when there are none. args::from_env()
    /// reads the arguments out of them.
    fn get_args_region() -> Option<&'static [u8]> {
        unimplemented!()
    }
    /// Looks up `host`, a name such as "example.com" or an address
    /// such as "10.0.2.15", and writes its addresses to `result`.
    /// Returns how many addresses it has written, or a negative
    /// number when none was found.
    fn nslookup(_host: &str, _result: &mut [RawIpV4Addr]) -> i64 {
        unimplemented!()
    }
    /// Opens a TCP connection to `port` of the address `ip`. Returns
    /// the handle of the connection, which is not negative, or a
    /// negative number when the connection could not be opened. Only
    /// the connection that was opened last can be used.
    fn open_tcp_socket(_ip: RawIpV4Addr, _port: u16) -> i64 {
        unimplemented!()
    }
    /// Sends `buf` over the connection of `handle`. Returns how many
    /// bytes were sent, or a negative number when it failed.
    fn write_to_tcp_socket(_handle: i64, _buf: &[u8]) -> i64 {
        unimplemented!()
    }
    /// Reads what has arrived on the connection of `handle` into
    /// `buf`, after waiting for the first byte. Returns how many
    /// bytes were read, 0 when the peer has closed the connection
    /// and nothing is left, or a negative number when it failed.
    fn read_from_tcp_socket(_handle: i64, _buf: &mut [u8]) -> i64 {
        unimplemented!()
    }
}
