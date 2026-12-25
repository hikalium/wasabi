use crate::result::Result;
use crate::x86::busy_loop_hint;
use crate::x86::read_io_port_u8;
use crate::x86::write_io_port_u8;
use core::fmt;

// c.f. https://wiki.osdev.org/Serial_Ports

pub struct SerialPort {
    base: u16,
}
impl SerialPort {
    pub fn new(base: u16) -> Self {
        Self { base }
    }
    pub fn new_for_com1() -> Self {
        // Use COM1 at I/O port 0x3f8
        Self::new(0x3f8)
    }
    pub fn init(&mut self) {
        // Disable all interrupts
        write_io_port_u8(self.base + 1, 0x00);
        // Enable DLAB (set baud rate divisor)
        write_io_port_u8(self.base + 3, 0x80);
        // baud rate = (115200 / BAUD_DIVISOR)
        const BAUD_DIVISOR: u16 = 0x0001;
        write_io_port_u8(self.base, (BAUD_DIVISOR & 0xff) as u8);
        write_io_port_u8(self.base + 1, (BAUD_DIVISOR >> 8) as u8);
        // 8 bits, no parity, one stop bit
        write_io_port_u8(self.base + 3, 0x03);
        // Enable FIFO, clear them, with 14-byte threshold
        write_io_port_u8(self.base + 2, 0xC7);
        // IRQs enabled, RTS/DSR set
        write_io_port_u8(self.base + 4, 0x0B);
    }
    pub fn enable_fifo(&self) {
        // Bit 0 of the FIFO Control Register enables the FIFOs.
        // The bits that clear them stay 0, so the bytes that
        // were already received are kept.
        write_io_port_u8(self.base + 2, 0x01);
    }
    pub fn loopback_test(&self) -> Result<()> {
        // Set in loopback mode
        write_io_port_u8(self.base + 4, 0x1e);
        self.send_char('T');
        if self.try_read().ok_or("loopback_test failed: No response")? != b'T' {
            return Err("loopback_test failed: wrong data received");
        }
        // Return to the normal mode
        write_io_port_u8(self.base + 4, 0x0f);
        Ok(())
    }
    pub fn send_char(&self, c: char) {
        while (read_io_port_u8(self.base + 5) & 0x20) == 0 {
            busy_loop_hint();
        }
        write_io_port_u8(self.base, c as u8)
    }
    pub fn send_str(&self, s: &str) {
        let mut sc = s.chars();
        let slen = s.chars().count();
        for _ in 0..slen {
            self.send_char(sc.next().unwrap());
        }
    }
    pub fn try_read(&self) -> Option<u8> {
        if read_io_port_u8(self.base + 5) & 0x01 == 0 {
            None
        } else {
            // Read one byte and keep the rest in the FIFO
            // for the next calls.
            Some(read_io_port_u8(self.base))
        }
    }
}
impl fmt::Write for SerialPort {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let serial = Self::default();
        serial.send_str(s);
        Ok(())
    }
}
impl Default for SerialPort {
    fn default() -> Self {
        Self::new_for_com1()
    }
}

#[test_case]
fn bytes_received_in_a_row_are_all_read() {
    let sp = SerialPort::default();
    // Start from the state after a reset, where the FIFOs are disabled.
    write_io_port_u8(sp.base + 2, 0x00);
    sp.enable_fifo();
    // In the loopback mode, the port receives the bytes that it sent.
    write_io_port_u8(sp.base + 4, 0x1e);
    sp.send_str("abc");
    let received = [sp.try_read(), sp.try_read(), sp.try_read(), sp.try_read()];
    // Return to the normal mode
    write_io_port_u8(sp.base + 4, 0x0f);
    assert_eq!(received, [Some(b'a'), Some(b'b'), Some(b'c'), None]);
}
