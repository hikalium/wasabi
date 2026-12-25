//! Runs the OS in QEMU and lets a test use it from the outside: write
//! to its serial port and wait for what it prints there.
//!
//! The OS is started with `cargo run`, the same way as by hand, so
//! scripts/launch_qemu.sh decides how QEMU runs. That script connects
//! the serial port of the OS to the standard input and output of
//! QEMU, which this program holds.

use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::process::Child;
use std::process::ChildStdin;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::thread::sleep;
use std::time::Duration;
use std::time::Instant;

pub type Result<T> = std::result::Result<T, String>;

/// The first line that the OS prints.
const FIRST_LINE: &str = "Booting WasabiOS...";
/// How long the build, the firmware and the boot of the OS may take.
const BOOT_TIMEOUT: Duration = Duration::from_secs(120);
/// The OS has booted when it has printed nothing for this long.
const BOOT_SILENCE: Duration = Duration::from_secs(2);
/// How long expect() waits for the text.
const EXPECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The OS takes one byte from the serial port every 20 ms.
const SERIAL_INTERVAL: Duration = Duration::from_millis(50);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Ctrl-A and then x in its standard input tells QEMU to quit.
const QUIT_QEMU: &[u8] = b"\x01x";

/// What the OS has printed so far. The thread that reads the output
/// of QEMU adds to it, and the test looks into it.
#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    last_change: Option<Instant>,
    /// QEMU has closed its output, which it does when it quits.
    closed: bool,
}

impl Output {
    /// Looks for `text` in what was printed after the first `from`
    /// bytes, and returns where the text ends.
    fn find(&self, text: &str, from: usize) -> Option<usize> {
        let text = text.as_bytes();
        self.bytes[from..]
            .windows(text.len())
            .position(|w| w == text)
            .map(|at| from + at + text.len())
    }
}

/// The OS, running in QEMU.
pub struct Os {
    /// `cargo run`, which runs QEMU.
    qemu: Child,
    /// The standard input of QEMU: the way into the serial port.
    serial: ChildStdin,
    output: Arc<Mutex<Output>>,
    /// How much of the output expect() has gone through.
    checked: usize,
}

impl Os {
    /// Starts the OS and waits until it has booted.
    pub fn boot() -> Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        // This program runs under cargo too, with the toolchain that
        // this directory names. Take that out of the environment, so
        // that the OS builds with the toolchain of its own.
        let mut qemu = Command::new("cargo")
            .arg("run")
            .current_dir(root)
            .env_remove("RUSTUP_TOOLCHAIN")
            .env_remove("CARGO")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cargo run did not start: {e}"))?;
        let serial = qemu.stdin.take().expect("stdin is piped");
        let mut stdout = qemu.stdout.take().expect("stdout is piped");
        let output = Arc::new(Mutex::new(Output::default()));
        let output_of_reader = output.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let n = stdout.read(&mut buf).unwrap_or(0);
                let mut output = output_of_reader.lock().unwrap();
                if n == 0 {
                    output.closed = true;
                    return;
                }
                output.bytes.extend(&buf[..n]);
                output.last_change = Some(Instant::now());
                // Show the output of the OS in the log of the test.
                let _ = std::io::stdout().write_all(&buf[..n]);
                let _ = std::io::stdout().flush();
            }
        });
        let mut os = Self {
            qemu,
            serial,
            output,
            checked: 0,
        };
        os.expect_within(FIRST_LINE, BOOT_TIMEOUT)?;
        os.wait_for_silence()?;
        Ok(os)
    }
    /// Waits until the OS has stopped printing: it has gone through
    /// its boot and waits for input now.
    fn wait_for_silence(&self) -> Result<()> {
        let deadline = Instant::now() + BOOT_TIMEOUT;
        loop {
            let output = self.output.lock().unwrap();
            if output.closed {
                return Err("QEMU has quit during the boot".to_string());
            }
            if output
                .last_change
                .is_some_and(|t| t.elapsed() >= BOOT_SILENCE)
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("the OS does not stop printing".to_string());
            }
            drop(output);
            sleep(POLL_INTERVAL);
        }
    }
    /// Waits until the OS prints `text`. Only what comes after the
    /// text of the last expect() counts, so a text that the OS prints
    /// twice can be waited for twice.
    pub fn expect(&mut self, text: &str) -> Result<()> {
        self.expect_within(text, EXPECT_TIMEOUT)
    }
    fn expect_within(&mut self, text: &str, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let output = self.output.lock().unwrap();
            if let Some(end) = output.find(text, self.checked) {
                self.checked = end;
                return Ok(());
            }
            if output.closed {
                return Err(format!("QEMU has quit before {text:?} came"));
            }
            if Instant::now() >= deadline {
                return Err(format!("{text:?} did not come in time"));
            }
            drop(output);
            sleep(POLL_INTERVAL);
        }
    }
    /// Sends `text` to the serial port of the OS, byte by byte.
    pub fn send_to_serial(&mut self, text: &str) -> Result<()> {
        for b in text.bytes() {
            self.serial
                .write_all(&[b])
                .and_then(|()| self.serial.flush())
                .map_err(|e| format!("serial: {e}"))?;
            sleep(SERIAL_INTERVAL);
        }
        Ok(())
    }
}

impl Drop for Os {
    /// Tells QEMU to quit, so that no QEMU stays behind when the test
    /// ends, whether it has passed or failed.
    fn drop(&mut self) {
        let _ = self.serial.write_all(QUIT_QEMU);
        let _ = self.serial.flush();
        let _ = self.qemu.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_looks_only_after_the_given_position() {
        let output = Output {
            bytes: b"> uname\nWasabiOS\n> uname\nWasabiOS\n".to_vec(),
            ..Output::default()
        };
        assert_eq!(output.find("WasabiOS", 0), Some(16));
        assert_eq!(output.find("WasabiOS", 16), Some(33));
        assert_eq!(output.find("WasabiOS", 33), None);
    }
}
