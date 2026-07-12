//! Runs the OS in QEMU and lets a test use it from the outside: press
//! the keys of its keyboard, write to its serial port, and wait for
//! what it prints there.
//!
//! The OS is started with `cargo run`, the same way as by hand, so
//! scripts/launch_qemu.sh decides how QEMU runs. That script connects
//! the serial port of the OS to the standard input and output of
//! QEMU, which this program holds. It also makes QEMU listen on a TCP
//! port for the commands of its monitor. `sendkey`, one of those
//! commands, presses a key of the keyboard of QEMU.

use std::io::Read;
use std::io::Write;
use std::net::TcpStream;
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
/// Where scripts/launch_qemu.sh makes QEMU listen for the commands of
/// its monitor.
const MONITOR_ADDR: &str = "127.0.0.1:2345";
/// What the monitor prints when it is ready for the next command.
const MONITOR_PROMPT: &[u8] = b"(qemu) ";
/// How long the monitor may take to run one command.
const MONITOR_TIMEOUT: Duration = Duration::from_secs(5);
/// QEMU holds a key down for 100 ms. The next key waits until the
/// last one is up again.
const KEY_INTERVAL: Duration = Duration::from_millis(150);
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

/// The name that the `sendkey` command of QEMU has for the key that
/// types `c` on a US keyboard.
fn key_name(c: char) -> Result<String> {
    let name = match c {
        'a'..='z' | '0'..='9' => return Ok(c.to_string()),
        'A'..='Z' => return Ok(format!("shift-{}", c.to_ascii_lowercase())),
        ' ' => "spc",
        '\n' => "ret",
        '\x08' => "backspace",
        '-' => "minus",
        '=' => "equal",
        ',' => "comma",
        '.' => "dot",
        '/' => "slash",
        _ => return Err(format!("no key is known for {c:?}")),
    };
    Ok(name.to_string())
}

/// Reads what the monitor prints up to its next prompt.
fn read_to_prompt(monitor: &mut TcpStream) -> Result<String> {
    let mut reply = Vec::new();
    let mut buf = [0u8; 4096];
    while !reply.ends_with(MONITOR_PROMPT) {
        match monitor.read(&mut buf) {
            Ok(n) if n > 0 => reply.extend(&buf[..n]),
            _ => return Err("the monitor does not answer".to_string()),
        }
    }
    reply.truncate(reply.len() - MONITOR_PROMPT.len());
    Ok(String::from_utf8_lossy(&reply).to_string())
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
    /// Where the output of the last boot starts.
    booted_at: usize,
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
            booted_at: 0,
        };
        os.wait_for_boot()?;
        Ok(os)
    }
    /// Waits until the OS prints its first line and goes through its
    /// boot. A machine that is reset boots the OS once more.
    pub fn wait_for_boot(&mut self) -> Result<()> {
        self.expect_within(FIRST_LINE, BOOT_TIMEOUT)?;
        self.booted_at = self.checked;
        self.wait_for_silence()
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
    /// Waits until the OS prints `text`, and counts what it has printed
    /// since the last boot too. This is for a task that prints in its
    /// own time, such as the driver of a device.
    pub fn expect_since_boot(&mut self, text: &str) -> Result<()> {
        let checked = self.checked;
        self.checked = self.booted_at;
        let result = self.expect(text);
        self.checked = checked;
        result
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
    /// Runs a command of the monitor of QEMU and returns what the
    /// monitor printed for it.
    pub fn monitor(&self, command: &str) -> Result<String> {
        let failed = |e| format!("monitor: {command}: {e}");
        let mut monitor = TcpStream::connect(MONITOR_ADDR).map_err(failed)?;
        monitor
            .set_read_timeout(Some(MONITOR_TIMEOUT))
            .map_err(failed)?;
        // The monitor greets, echoes the command, then prints its reply.
        read_to_prompt(&mut monitor)?;
        monitor
            .write_all(format!("{command}\n").as_bytes())
            .map_err(failed)?;
        let reply = read_to_prompt(&mut monitor)?;
        let reply = reply.split_once('\n').map_or("", |(_, rest)| rest);
        Ok(reply.trim().to_string())
    }
    /// Presses one key of the keyboard of QEMU. `key` is the name
    /// that the `sendkey` command has for it, such as "a", "ret" or
    /// "ctrl-spc".
    pub fn press_key(&self, key: &str) -> Result<()> {
        // sendkey prints nothing unless it does not know the key.
        let reply = self.monitor(&format!("sendkey {key}"))?;
        if !reply.is_empty() {
            return Err(format!("sendkey {key}: {reply}"));
        }
        sleep(KEY_INTERVAL);
        Ok(())
    }
    /// Types `text` on the keyboard of QEMU, key by key.
    pub fn press_keys(&self, text: &str) -> Result<()> {
        for c in text.chars() {
            self.press_key(&key_name(c)?)?;
        }
        Ok(())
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
    #[test]
    fn keys_have_the_names_of_sendkey() {
        assert_eq!(key_name('u'), Ok("u".to_string()));
        assert_eq!(key_name('7'), Ok("7".to_string()));
        assert_eq!(key_name('U'), Ok("shift-u".to_string()));
        assert_eq!(key_name(' '), Ok("spc".to_string()));
        assert_eq!(key_name('\n'), Ok("ret".to_string()));
        assert_eq!(key_name('\x08'), Ok("backspace".to_string()));
        assert!(key_name('あ').is_err());
    }
}
