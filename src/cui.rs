extern crate alloc;

use crate::acpi::RebootParams;
use crate::app::AppTask;
use crate::app::LoadedApp;
use crate::dns;
use crate::elf::Elf64Header;
use crate::error;
use crate::executor::sleep;
use crate::executor::spawn_global;
use crate::executor::yield_execution;
use crate::font::get_glyph_width;
use crate::fs::find_root_file;
use crate::fs::root_files;
use crate::graphics::draw_button;
use crate::graphics::draw_line;
use crate::graphics::draw_str_fg;
use crate::graphics::fill_rect;
use crate::graphics::Bitmap;
use crate::graphics::Rect;
use crate::gui::global_vram_resolutions;
use crate::gui::GLOBAL_VRAM;
use crate::hpet::global_timestamp;
use crate::http;
use crate::ime::InputEditResult;
use crate::ime::InputMethodEditor;
use crate::info;
use crate::init::EFI_MEMORY_MAP;
use crate::init::REBOOT_PARAMS;
use crate::input::KeyInput;
use crate::input::MouseEvent;
use crate::input::PointerPosition;
use crate::input::GLOBAL_INPUT_MANAGER;
use crate::ip::parse_ipv4;
use crate::ip::IpV4Addr;
use crate::keyboard::KeyEvent;
use crate::mutex::Mutex;
use crate::net;
use crate::nic;
use crate::print;
use crate::print::console_top;
use crate::print::cursor_position;
use crate::println;
use crate::result::Result;
use crate::tablet::set_debug_mouse;
use crate::warn;
use crate::x86::AppExit;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::future::Future;
use core::mem::swap;
use core::pin::Pin;
use core::ptr::read_volatile;
use core::ptr::write_volatile;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering;
use core::time::Duration;

// IME on/off is global state: the Console reads it on every key, and
// the `ime` command, which runs outside the Console, changes it.
static IS_IME_ENABLED: AtomicBool = AtomicBool::new(false);
pub fn is_ime_enabled() -> bool {
    IS_IME_ENABLED.load(Ordering::Relaxed)
}
pub fn set_ime_enabled(choice: bool) {
    IS_IME_ENABLED.store(choice, Ordering::Relaxed);
    let (vw, vh) = global_vram_resolutions();
    let buf = &mut *GLOBAL_VRAM.lock();
    // Ignore failure (e.g. zero-resolution VRAM under the test harness).
    let _ = fill_rect(buf, 0x000000, vw - 16, vh - 16, 16, 16);
    draw_str_fg(
        buf,
        vw - 16,
        vh - 16,
        0xffffff,
        if choice { "あ" } else { "Aa" },
    );
}

// One char of the input line together with how it is drawn: pending
// text is underlined, committed text is not.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct StyledChar {
    ch: char,
    underline: bool,
}

// The committed text followed by the pending text, underlined.
fn styled_line(committed: &str, pending: &str) -> Vec<StyledChar> {
    let committed = committed.chars().map(|ch| StyledChar {
        ch,
        underline: false,
    });
    let pending = pending.chars().map(|ch| StyledChar {
        ch,
        underline: true,
    });
    committed.chain(pending).collect()
}

// How many 8-pixel cells c takes on screen, by the same rule as
// BitmapTextWriter (a char missing from the font takes none).
fn glyph_cells(c: char) -> usize {
    (get_glyph_width(c) / 8) as usize
}

// Encodes the redraw from old to new as one string: erase the tail of
// old that differs, then draw the tail of new, switching the underline
// on and off as needed. Empty when nothing changed.
fn encode_line_diff(old: &[StyledChar], new: &[StyledChar]) -> String {
    let common = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if old.len() == common && new.len() == common {
        return String::new();
    }
    let mut out = String::from("\x1b[24m");
    // Terminals only move the cursor on Backspace, so erase the old
    // tail by overwriting it with spaces, then back up over them.
    let old_cells: usize =
        old[common..].iter().map(|sc| glyph_cells(sc.ch)).sum();
    out.push_str(&"\x08".repeat(old_cells));
    out.push_str(&" ".repeat(old_cells));
    out.push_str(&"\x08".repeat(old_cells));
    let mut underline = false;
    for sc in &new[common..] {
        if sc.underline != underline {
            out.push_str(if sc.underline { "\x1b[4m" } else { "\x1b[24m" });
            underline = sc.underline;
        }
        out.push(sc.ch);
    }
    if underline {
        out.push_str("\x1b[24m");
    }
    out
}

// How many candidates the candidate window shows at once.
const CANDIDATE_WINDOW_SLOTS: usize = 3;

// Returns the y of the candidate window for a cursor at `cursor_y`:
// the line below it. The line below the bottom one of the screen is
// the top one of the console, as for the text writer.
fn candidate_window_y(
    cursor_y: i64,
    screen_height: i64,
    console_top: i64,
) -> i64 {
    if cursor_y + 16 < screen_height {
        cursor_y + 16
    } else {
        console_top
    }
}

// The page of candidates that the selected one is on, and where the
// selected one is within that page.
fn candidate_page(candidates: &[String], index: usize) -> (&[String], usize) {
    let start = index / CANDIDATE_WINDOW_SLOTS * CANDIDATE_WINDOW_SLOTS;
    let end = (start + CANDIDATE_WINDOW_SLOTS).min(candidates.len());
    (&candidates[start..end], index - start)
}

fn text_width(s: &str) -> i64 {
    s.chars().map(get_glyph_width).sum()
}

pub struct Console {
    prev_cmd: Option<String>,
    input_buf: String,
    prev_input_was_cr: bool,
    ctrl_is_pressed: bool,
    shift_is_pressed: bool,
    ime: InputMethodEditor,
    // Where the candidate window is drawn, while it is shown.
    candidate_window: Option<Rect>,
}
impl Default for Console {
    fn default() -> Self {
        let mut ime = InputMethodEditor::default();
        ime.init_dict();
        Self {
            prev_cmd: None,
            input_buf: String::new(),
            prev_input_was_cr: false,
            ctrl_is_pressed: false,
            shift_is_pressed: false,
            ime,
            candidate_window: None,
        }
    }
}
impl Console {
    /// Maps raw newline characters onto [`KeyEvent::Enter`] so that CR,
    /// LF, and CRLF inputs all trigger the command exactly once: some
    /// input sources send CR for the Enter key, some send LF, and some
    /// send the CRLF pair. Returns `None` when the event should be
    /// dropped (the LF right after a CR, i.e. the second half of a
    /// CRLF). The "was the previous input a CR?" state is kept in
    /// `self.prev_input_was_cr`.
    fn normalize_newline(&mut self, e: KeyEvent) -> Option<KeyEvent> {
        let was_cr = self.prev_input_was_cr;
        self.prev_input_was_cr = matches!(e, KeyEvent::Char('\r'));
        match e {
            KeyEvent::Char('\r') => Some(KeyEvent::Enter),
            KeyEvent::Char('\n') if was_cr => None,
            KeyEvent::Char('\n') => Some(KeyEvent::Enter),
            e => Some(e),
        }
    }
    // The input line as it should look on screen right now.
    fn line(&self) -> Vec<StyledChar> {
        styled_line(&self.input_buf, self.ime.pending())
    }
    // Brings the screen from the old line to the current one in a
    // single print, so erase, redraw, and underline changes are not
    // interleaved with other output.
    fn redraw(&self, old: &[StyledChar]) {
        print!("{}", encode_line_diff(old, &self.line()));
    }
    // Edits the committed text directly: append c, or on Backspace
    // remove the last char.
    fn edit_committed(&mut self, c: char) {
        if c == '\x08' {
            self.input_buf.pop();
        } else {
            self.input_buf.push(c);
        }
    }
    // Moves the IME's pending text onto the end of the committed line.
    fn commit_pending(&mut self) {
        let pending = self.ime.take_pending();
        self.input_buf.push_str(&pending);
    }
    // Shows the candidates of the phrase being converted on the line
    // below the pending text, the selected one highlighted, or takes
    // the window down when no conversion is in progress. Like the IME
    // indicator it is drawn straight into VRAM rather than printed, so
    // it stays out of the text stream (terminals do not see it).
    fn update_candidate_window(&mut self) {
        let (cx, cy) = cursor_position();
        let (_, vh) = global_vram_resolutions();
        let top = console_top();
        let buf = &mut *GLOBAL_VRAM.lock();
        if let Some(r) = self.candidate_window.take() {
            let _ = fill_rect(buf, 0x000000, r.x(), r.y(), r.w(), r.h());
        }
        let Some((candidates, index)) = self.ime.candidates() else {
            return;
        };
        let (page, selected) = candidate_page(candidates, index);
        // Below the start of the pending text.
        let x = (cx - text_width(self.ime.pending())).max(0);
        let y = candidate_window_y(cy, vh, top);
        let w = page.iter().map(|c| text_width(c) + 8).sum::<i64>() + 8;
        let _ = fill_rect(buf, 0x404040, x, y, w, 16);
        let mut cx = x + 8;
        for (i, c) in page.iter().enumerate() {
            let cw = text_width(c);
            let fg = if i == selected {
                let _ = fill_rect(buf, 0xffffff, cx, y, cw, 16);
                0x000000
            } else {
                0xffffff
            };
            draw_str_fg(buf, cx, y, fg, c);
            cx += cw + 8;
        }
        self.candidate_window = Rect::new(x, y, w, 16);
    }
    pub fn handle_key_down(&mut self, e: KeyEvent) {
        let e = match self.normalize_newline(e) {
            Some(e) => e,
            None => return,
        };
        // The `ime off` command can disable the IME while text is still
        // pending; nothing else will ever confirm it, so commit it here.
        if !is_ime_enabled() && !self.ime.pending().is_empty() {
            let old = self.line();
            self.commit_pending();
            self.redraw(&old);
        }
        let old = self.line();
        match e {
            KeyEvent::Char(c) => {
                if c == ' ' && self.ctrl_is_pressed {
                    let enable = !is_ime_enabled();
                    set_ime_enabled(enable);
                    if !enable {
                        self.commit_pending();
                    }
                } else if c == ' '
                    && self.shift_is_pressed
                    && self.ime.step_candidate(-1).is_some()
                {
                    // Shift+Space goes back to the previous candidate.
                } else if is_ime_enabled() {
                    // On UpdatePendingString the IME already holds the
                    // new pending text; the redraw below shows it.
                    let result = self.ime.send_key_down(KeyEvent::Char(c));
                    if result == InputEditResult::PassThrough {
                        self.edit_committed(c);
                    }
                } else {
                    self.edit_committed(c);
                }
            }
            // While candidates are being chosen, the cursor keys move
            // through them: right and down go on, left and up go back.
            KeyEvent::CursorRight | KeyEvent::CursorDown
                if self.ime.candidates().is_some() =>
            {
                self.ime.step_candidate(1);
            }
            KeyEvent::CursorLeft | KeyEvent::CursorUp
                if self.ime.candidates().is_some() =>
            {
                self.ime.step_candidate(-1);
            }
            KeyEvent::CursorUp => {
                if let Some(mut prev_cmd) = self.prev_cmd.take() {
                    // The recalled line replaces the whole line, so
                    // settle the pending text into it first.
                    self.commit_pending();
                    self.redraw(&old);
                    self.update_candidate_window();
                    swap(&mut prev_cmd, &mut self.input_buf);
                    self.prev_cmd = Some(prev_cmd);
                    print!("\n{}", self.input_buf);
                    return;
                }
            }
            KeyEvent::Enter => {
                // Enter confirms pending text first; only a second Enter
                // with nothing pending runs the line as a command.
                if !self.ime.pending().is_empty() {
                    self.commit_pending();
                } else {
                    println!();
                    if let Err(e) = run_cmd(&self.input_buf) {
                        error!("{e}: {}", self.input_buf)
                    }
                    let mut prev_cmd = String::new();
                    swap(&mut prev_cmd, &mut self.input_buf);
                    self.prev_cmd = Some(prev_cmd);
                    // A foreground job owns the screen until it ends,
                    // so the prompt waits for that.
                    if !has_foreground_job() {
                        print!("> ");
                    }
                    return;
                }
            }
            KeyEvent::CtrlLeft => {
                self.ctrl_is_pressed = true;
            }
            KeyEvent::ShiftLeft => {
                self.shift_is_pressed = true;
            }
            e => warn!("Unhandled input: {e:?}"),
        }
        self.redraw(&old);
        self.update_candidate_window();
    }
    pub fn handle_key_up(&mut self, e: KeyEvent) {
        match e {
            KeyEvent::CtrlLeft => self.ctrl_is_pressed = false,
            KeyEvent::ShiftLeft => self.shift_is_pressed = false,
            _ => {}
        }
    }
    pub fn handle_key_input(&mut self, k: KeyInput) {
        match k {
            KeyInput::Down(e) => self.handle_key_down(e),
            KeyInput::Up(e) => self.handle_key_up(e),
        }
    }
}

// A command that wants the keys for itself leaves its work here
// instead of spawning it. The console task then runs it to the end
// before taking the next key, so the keys typed in the meantime are
// left in the queue for the job to take.
type ForegroundJob = Pin<Box<dyn Future<Output = Result<()>>>>;
static FOREGROUND_JOB: Mutex<Option<ForegroundJob>> = Mutex::new(None);
pub fn run_in_foreground(job: impl Future<Output = Result<()>> + 'static) {
    *FOREGROUND_JOB.lock() = Some(Box::pin(job));
}
fn has_foreground_job() -> bool {
    FOREGROUND_JOB.lock().is_some()
}

// Hands one key input to the Console. When that made a command leave
// a foreground job, runs the job to the end and shows the prompt that
// the Console held back.
async fn handle_key_input(console: &mut Console, k: KeyInput) {
    console.handle_key_input(k);
    // Take the job out first: the lock must not be held while it runs.
    let job = FOREGROUND_JOB.lock().take();
    if let Some(job) = job {
        if let Err(e) = job.await {
            error!("{e}");
        }
        print!("> ");
    }
}

// The one Console of the system. Every device with keys puts its
// inputs into GLOBAL_INPUT_MANAGER, and this task hands them to the
// Console in the order they arrived.
pub async fn console_task() -> Result<()> {
    let mut console = Console::default();
    loop {
        while let Some(k) = GLOBAL_INPUT_MANAGER.pop_key_input() {
            handle_key_input(&mut console, k).await;
        }
        sleep(Duration::from_millis(10)).await;
    }
}

pub fn run_cmd_debug(args: &[&str]) -> Result<()> {
    if "mouse" == *args.get(1).unwrap_or(&"") {
        match *args.get(2).unwrap_or(&"") {
            "on" => {
                set_debug_mouse(true);
                info!("mouse debug is on");
                return Ok(());
            }
            "off" => {
                set_debug_mouse(false);
                info!("mouse debug is off");
                return Ok(());
            }
            _ => error!("Expected on or off"),
        };
    }
    info!("Usage:");
    info!("- debug mouse on|off");
    Ok(())
}

pub fn run_cmd_ime(args: &[&str]) -> Result<()> {
    match *args.get(1).unwrap_or(&"") {
        "on" => {
            set_ime_enabled(true);
            info!("ime is on");
            return Ok(());
        }
        "off" => {
            set_ime_enabled(false);
            info!("ime is off");
            return Ok(());
        }
        "" => {
            info!("ime is {}", if is_ime_enabled() { "on" } else { "off" });
            return Ok(());
        }
        _ => error!("Expected on or off"),
    };
    info!("Usage:");
    info!("- ime [on|off]");
    Ok(())
}

pub fn run_cmd_show(args: &[&str]) -> Result<()> {
    if "mmap" == *args.get(1).unwrap_or(&"") {
        if let Some(mmap) = EFI_MEMORY_MAP.lock().as_ref() {
            for e in mmap.iter() {
                println!("{e:?}");
            }
        } else {
            println!("EFI_MEMORY_MAP is not set")
        }
    } else {
        info!("Usage:");
        info!("- show mmap");
    }
    Ok(())
}

fn parse_hex(s: &str) -> Result<u64> {
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u64::from_str_radix(s, 16).map_err(|_| "not a hex number")
}

/// Raw MMIO peek/poke, for bringing up a device register by register from
/// the shell. Deliberately unguarded apart from alignment: a wrong
/// address here can hang the machine, which is the price of being able
/// to try one before rebuilding.
pub fn run_cmd_md(args: &[&str]) -> Result<()> {
    let (Some(addr), width) =
        (args.get(1), args.first().copied().unwrap_or(""))
    else {
        info!("Usage: md <hex-addr> [count]   (mdb for bytes)");
        return Ok(());
    };
    let addr = parse_hex(addr)?;
    let count = match args.get(2) {
        Some(s) => parse_hex(s)? as usize,
        None => 4,
    };
    if width == "mdb" {
        for i in 0..count {
            let p = (addr as usize + i) as *const u8;
            let v = unsafe { read_volatile(p) };
            println!("{:#018X}: {v:#04X}", p as usize);
        }
        return Ok(());
    }
    if addr % 4 != 0 {
        return Err("md: address must be 4-byte aligned");
    }
    for i in 0..count {
        let p = (addr as usize + i * 4) as *const u32;
        let v = unsafe { read_volatile(p) };
        println!("{:#018X}: {v:#010X}", p as usize);
    }
    Ok(())
}

pub fn run_cmd_mw(args: &[&str]) -> Result<()> {
    let (Some(addr), Some(value)) = (args.get(1), args.get(2)) else {
        info!("Usage: mw <hex-addr> <hex-value>   (mwb for bytes)");
        return Ok(());
    };
    let addr = parse_hex(addr)?;
    let value = parse_hex(value)?;
    if args.first().copied().unwrap_or("") == "mwb" {
        let p = addr as usize as *mut u8;
        unsafe { write_volatile(p, value as u8) };
        println!("{:#018X} <- {:#04X}", p as usize, value as u8);
        return Ok(());
    }
    if addr % 4 != 0 {
        return Err("mw: address must be 4-byte aligned");
    }
    let p = addr as usize as *mut u32;
    unsafe { write_volatile(p, value as u32) };
    println!("{:#018X} <- {:#010X}", p as usize, value as u32);
    Ok(())
}

// Cfg-selected at the consumer's compile time — proc-macros don't
// see the consumer's target_arch in their environment, but `cfg`
// attributes do.
#[cfg(target_arch = "x86_64")]
const TARGET_ARCH: &str = "x86_64";
#[cfg(not(target_arch = "x86_64"))]
const TARGET_ARCH: &str = "unknown";

pub fn run_cmd_uname(_args: &[&str]) -> Result<()> {
    println!(
        "WasabiOS {} ({}) {}",
        env!("CARGO_PKG_VERSION"),
        version_macro::git_hash!(),
        TARGET_ARCH,
    );
    Ok(())
}

#[cfg(test)]
mod uname_tests {
    use super::TARGET_ARCH;

    #[test_case]
    fn target_arch_is_known() {
        assert_ne!(TARGET_ARCH, "unknown");
    }

    #[test_case]
    fn git_hash_is_known() {
        assert_ne!(version_macro::git_hash!(), "unknown");
    }
}

#[cfg(test)]
mod ime_tests {
    use super::is_ime_enabled;
    use super::run_cmd;

    #[test_case]
    fn ime_command_toggles_state() {
        run_cmd("ime off").unwrap();
        assert!(!is_ime_enabled());
        run_cmd("ime on").unwrap();
        assert!(is_ime_enabled());
        run_cmd("ime off").unwrap();
        assert!(!is_ime_enabled());
    }
}

pub fn run_cmd_reboot(_args: &[&str]) -> Result<()> {
    let params = (*REBOOT_PARAMS.lock())
        .as_ref()
        .ok_or("RESET_PARAMS not set so can't reboot via ACPI")?
        .clone();
    info!("Using params: {params:?}");
    info!("Rebooting...");
    match params {
        RebootParams::Memory { addr, value } => unsafe {
            write_volatile(addr as *mut u8, value)
        },
        RebootParams::Io { addr, value } => {
            crate::x86::write_io_port_u8(addr, value)
        }
    }
    Ok(())
}

pub fn run_cmd_ls(_args: &[&str]) -> Result<()> {
    for file in root_files() {
        println!("{:>8} {}", file.data().len(), file.name());
    }
    Ok(())
}

pub fn run_cmd_cat(args: &[&str]) -> Result<()> {
    let name = args.get(1).ok_or("Usage: cat <file>")?;
    let file = find_root_file(name).ok_or("No such file")?;
    let text = core::str::from_utf8(file.data())
        .or(Err("Not a text file in UTF-8"))?;
    print!("{text}");
    if !text.ends_with('\n') {
        println!();
    }
    Ok(())
}

/// Shows what the loader reads from an ELF file: the header, the
/// segments to load and the relocations.
pub fn run_cmd_readelf(args: &[&str]) -> Result<()> {
    let name = args.get(1).ok_or("Usage: readelf <file>")?;
    let file = find_root_file(name).ok_or("No such file")?;
    let file = file.data();
    let header = Elf64Header::parse(file)?;
    println!("type: {}", header.elf_type());
    println!("entry: {:#x}", header.entry());
    for s in header.load_segments(file)? {
        let flag = |on: bool, c: char| if on { c } else { '-' };
        println!(
            "LOAD vaddr={:#x} filesz={:#x} memsz={:#x} flags={}{}{}",
            s.vaddr,
            s.data.len(),
            s.mem_size,
            flag(s.readable, 'R'),
            flag(s.writable, 'W'),
            flag(s.executable, 'X'),
        );
    }
    for r in header.relocations(file)? {
        // The fields of a packed struct cannot be borrowed, which
        // println! does, so copy them out first.
        let (offset, addend) = (r.offset, r.addend);
        println!(
            "RELA offset={offset:#x} type={} addend={addend:#x}",
            r.relocation_type(),
        );
    }
    Ok(())
}

// Starts the file as an app. The app runs as a task of its own, and
// the foreground job that this leaves waits until that task ends: the
// prompt comes back then.
fn run_app(file: &[u8], args: &[&str]) -> Result<()> {
    let app = LoadedApp::load(file)?;
    let (start, end) = app.image_range();
    info!("app: loaded at {start:#X}..{end:#X}");
    info!("app: starting in ring 3 at {:#X}", app.entry());
    let task = AppTask::new(app, args)?;
    let is_done = Rc::new(Cell::new(false));
    let is_done_in_task = is_done.clone();
    spawn_global(async move {
        let exit = task.await;
        is_done_in_task.set(true);
        match exit? {
            AppExit::Exception(n) => {
                println!("app: stopped by the exception {n}")
            }
            AppExit::Exited(code) => println!("app: exited with {code}"),
        }
        Ok(())
    });
    run_in_foreground(async move {
        while !is_done.get() {
            yield_execution().await;
        }
        Ok(())
    });
    Ok(())
}

pub fn run_cmd(cmdline: &str) -> Result<()> {
    let args = cmdline.trim();
    let args: Vec<&str> = args.split(' ').collect();
    if let Some(&cmd) = args.first() {
        match cmd {
            "time" => {
                println!("{:?}", global_timestamp());
                Ok(())
            }
            "debug" => run_cmd_debug(&args),
            "ime" => run_cmd_ime(&args),
            "show" => run_cmd_show(&args),
            "ping" => run_cmd_ping(&args),
            "dns" | "nslookup" => run_cmd_dns(&args),
            "curl" => run_cmd_curl(&args),
            "reboot" | "r" => run_cmd_reboot(&args),
            "uname" => run_cmd_uname(&args),
            "md" | "mdb" => run_cmd_md(&args),
            "mw" | "mwb" => run_cmd_mw(&args),
            "demo" => run_cmd_demo(&args),
            "ls" => run_cmd_ls(&args),
            "cat" => run_cmd_cat(&args),
            "readelf" => run_cmd_readelf(&args),
            "hello" => {
                println!("こんにちは");
                Ok(())
            }
            "" => Ok(()),
            // What is not a command of the OS may be the name of an
            // app in the boot volume.
            _ => match find_root_file(cmd) {
                // The words of the line are the arguments of the app.
                Some(file) => run_app(file.data(), &args),
                None => Err("Unknown command"),
            },
        }
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod run_cmd_tests {
    use super::*;

    #[test_case]
    fn time_is_a_command_and_hoge_is_not() {
        assert_eq!(run_cmd("time"), Ok(()));
        assert_eq!(run_cmd("hoge"), Err("Unknown command"));
        // An empty line is not an error.
        assert_eq!(run_cmd(""), Ok(()));
    }

    #[test_case]
    fn first_word_of_the_line_is_the_command() {
        assert_eq!(run_cmd("time hoge"), Ok(()));
        assert_eq!(run_cmd(" time "), Ok(()));
        assert_eq!(run_cmd("hoge time"), Err("Unknown command"));
    }

    #[test_case]
    fn show_mmap_is_a_command() {
        assert_eq!(run_cmd("show mmap"), Ok(()));
        // Without mmap, it prints how to use the command.
        assert_eq!(run_cmd("show"), Ok(()));
    }

    #[test_case]
    fn reboot_writes_the_reset_value_to_the_reset_register() {
        // A byte of this test takes the place of the reset register,
        // so that the machine that runs the tests is not reset.
        let mut register = 0u8;
        let params = RebootParams::Memory {
            addr: &mut register as *mut u8 as usize,
            value: 0x06,
        };
        let old_params = REBOOT_PARAMS.lock().replace(params);
        assert_eq!(run_cmd("reboot"), Ok(()));
        assert_eq!(register, 0x06);
        // Without a reset register, the command fails.
        *REBOOT_PARAMS.lock() = None;
        assert!(run_cmd("reboot").is_err());
        *REBOOT_PARAMS.lock() = old_params;
    }

    #[test_case]
    fn r_is_a_short_name_of_reboot() {
        // Without a reset register, both fail for the same reason.
        let old_params = REBOOT_PARAMS.lock().take();
        assert!(run_cmd("reboot").is_err());
        assert_eq!(run_cmd("r"), run_cmd("reboot"));
        *REBOOT_PARAMS.lock() = old_params;
    }
}

async fn ping_once(
    target: IpV4Addr,
    seq: u16,
    payload: &[u8; net::PING_PAYLOAD_LEN],
) -> Result<()> {
    match net::ping_once_result(target, seq, payload).await? {
        Some((rtt, src)) => {
            let us = rtt.as_micros();
            println!(
                "{} bytes from {}: icmp_seq={} time={}.{:03} ms",
                net::PING_PAYLOAD_LEN + 8,
                src,
                seq,
                us / 1000,
                us % 1000,
            );
        }
        None => println!("Request timeout for icmp_seq={seq}"),
    }
    Ok(())
}

async fn ping_task(
    target: IpV4Addr,
    count: u16,
    payload: [u8; net::PING_PAYLOAD_LEN],
) -> Result<()> {
    println!("PING {target}: {} data bytes", net::PING_PAYLOAD_LEN);
    for seq in 1..=count {
        if let Err(e) = ping_once(target, seq, &payload).await {
            error!("ping: {e}");
            return Ok(());
        }
        if seq != count {
            sleep(Duration::from_millis(1000)).await;
        }
    }
    Ok(())
}

pub fn run_cmd_ping(args: &[&str]) -> Result<()> {
    let target = match args.get(1) {
        Some(s) if !s.is_empty() => parse_ipv4(s)?,
        _ => {
            info!("Usage: ping <ipv4> [count] [padding]");
            return Ok(());
        }
    };
    let count: u16 = match args.get(2) {
        Some(s) if !s.is_empty() => s.parse().map_err(|_| "ping: bad count")?,
        _ => 4,
    };
    // Everything after the count rides in the echo padding; rejoining
    // on ' ' keeps a multi-word message intact.
    let pad = if args.len() > 3 {
        args[3..].join(" ")
    } else {
        String::new()
    };
    spawn_global(ping_task(target, count, net::ping_payload(&pad)));
    Ok(())
}

const DNS_REPLY_TIMEOUT: Duration = Duration::from_millis(2000);

async fn dns_query(
    hostname: String,
    server: IpV4Addr,
    count: usize,
) -> Result<()> {
    let our_mac = nic::our_mac().ok_or("NCM not ready (no MAC)")?;
    if !nic::has_ip() {
        println!("dns: no IP yet (waiting for DHCP)");
        return Ok(());
    }

    let next_hop_mac = net::next_hop_mac(our_mac, server).await?;

    // One txid per query, so replies can be told apart — up to the 65536
    // a txid can hold, after which they necessarily repeat.
    let txid_base: u16 = 0x4321;
    dns::clear_response();
    if count > 1 {
        println!("Querying {server} for {hostname} ({count} queries) ...");
    } else {
        println!("Querying {server} for {hostname} ...");
    }

    let mut sent = 0usize;
    let mut replies = 0usize;
    let mut printed_addrs = false;
    // Only starts once the last query has actually left the tx queue.
    // Queuing a burst is instant; draining it is not, and a deadline
    // measured from either the start or the last enqueue would expire
    // while frames were still going out.
    let mut deadline = None;
    loop {
        // Fill the tx queue to its free space and no further. Handing
        // over more than that would make `enqueue_tx_frame` drop the
        // oldest pending frame, so a big burst would push out its own
        // earlier queries.
        for _ in 0..nic::tx_queue_free() {
            if sent == count {
                break;
            }
            let query = dns::build_query(
                our_mac,
                nic::our_ip(),
                next_hop_mac,
                server,
                &hostname,
                txid_base.wrapping_add(sent as u16),
            )?;
            nic::enqueue_tx_frame(query);
            sent += 1;
        }
        if sent == count && nic::tx_queue_len() == 0 && deadline.is_none() {
            deadline = Some(global_timestamp() + DNS_REPLY_TIMEOUT);
        }

        // Drain replies as they land, not just at the end: the mailbox
        // is bounded, so leaving them there while still sending would
        // lose the early ones.
        while let Some(frame) = dns::take_response() {
            let Some((_, addrs)) = dns::parse_response(&frame) else {
                continue;
            };
            replies += 1;
            // The answers are identical across the burst, so print the
            // first one and let the tally speak for the rest.
            if !printed_addrs {
                printed_addrs = true;
                if addrs.is_empty() {
                    println!("dns: no A records for {hostname}");
                } else {
                    for a in addrs {
                        println!("{hostname} has address {a}");
                    }
                }
            }
        }

        if replies >= count {
            if count > 1 {
                println!("dns: {replies}/{count} replies");
            }
            return Ok(());
        }
        if deadline.is_some_and(|d| global_timestamp() >= d) {
            if count > 1 {
                println!("dns: {replies}/{count} replies (timed out)");
            } else {
                println!("dns: timeout resolving {hostname}");
            }
            return Ok(());
        }
        sleep(Duration::from_millis(10)).await;
    }
}

pub fn run_cmd_dns(args: &[&str]) -> Result<()> {
    let hostname = match args.get(1) {
        Some(s) if !s.is_empty() => String::from(*s),
        _ => {
            info!("Usage: dns <hostname> [server-ipv4] [count]");
            return Ok(());
        }
    };
    let server = match args.get(2) {
        Some(s) if !s.is_empty() => parse_ipv4(s)?,
        _ => net::default_dns_server(),
    };
    // How many copies of the query to send. They leave as fast as the
    // tx queue drains, so a large count just takes a while.
    let count = match args.get(3) {
        Some(s) if !s.is_empty() => match s.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => {
                info!("dns: count must be a positive integer");
                return Ok(());
            }
        },
        _ => 1,
    };
    spawn_global(dns_query(hostname, server, count));
    Ok(())
}

/// Fetch `url` over HTTP and print the body of the response. The host
/// part may be an IPv4 address or a name to look up with DNS first.
async fn curl(url: String) -> Result<()> {
    let (host, path) = http::split_url(&url);
    let addr = net::lookup_host(host).await?[0];
    let res = http::http_get(addr, host, path).await?;
    if res.status != 200 {
        println!("curl: the server answered with status {}", res.status);
    }
    println!("{}", String::from_utf8_lossy(&res.body));
    Ok(())
}

pub fn run_cmd_curl(args: &[&str]) -> Result<()> {
    let url = match args.get(1) {
        Some(s) if !s.is_empty() => String::from(*s),
        _ => {
            info!("Usage: curl <url>");
            return Ok(());
        }
    };
    spawn_global(async {
        let result = curl(url).await;
        if let Err(e) = result {
            println!("curl: {e}");
        }
        Ok(())
    });
    Ok(())
}

async fn demo_mouse_event_inject_task() -> Result<()> {
    let (w, h) = global_vram_resolutions();
    let xrange = 0..w;
    let yrange = 0..h;
    let mut x = 0;
    let mut y = 0;
    let mut dx = 8;
    let mut dy = 8;
    for _ in 0..1000 {
        x += dx;
        y += dy;
        if !xrange.contains(&x) {
            dx = -dx;
            x += 2 * dx;
        }
        if !yrange.contains(&y) {
            dy = -dy;
            y += 2 * dy;
        }
        GLOBAL_INPUT_MANAGER.push_mouse_event(MouseEvent {
            position: PointerPosition::from_xy(x, y),
            ..Default::default()
        });
        sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

fn is_rect_pressed(rect: &Rect) -> bool {
    let e = GLOBAL_INPUT_MANAGER.current_mouse_state();

    e.button.l() && rect.contains_point(e.position.x, e.position.y)
}

async fn demo_button_task() -> Result<()> {
    let (vw, vh) = global_vram_resolutions();
    let button_rect = Rect::new(vw / 2, vh / 2, 128, 32)
        .ok_or("Failed to create button rect")?;
    let mut is_pressed_prev = true;
    let _ = fill_rect(
        &mut *GLOBAL_VRAM.lock(),
        0xcccccc,
        button_rect.x() - 10,
        button_rect.y() - 10,
        button_rect.w() + 20,
        button_rect.h() + 20,
    );
    loop {
        let is_pressed = is_rect_pressed(&button_rect);
        if is_pressed != is_pressed_prev {
            let _ = draw_button(
                &mut *GLOBAL_VRAM.lock(),
                vw / 2,
                vh / 2,
                128,
                32,
                0xcccccc,
                is_pressed,
            );
        }
        yield_execution().await;
        is_pressed_prev = is_pressed;
    }
}

// Draws the part of a stroke that lies between two samples of the
// mouse: a line from the old position to the new one, and only while
// the left button is held down through both.
fn draw_stroke<T: Bitmap>(
    buf: &mut T,
    color: u32,
    prev: MouseEvent,
    curr: MouseEvent,
) {
    if prev.button.l() && curr.button.l() {
        let _ = draw_line(
            buf,
            color,
            prev.position.x,
            prev.position.y,
            curr.position.x,
            curr.position.y,
        );
    }
}

// The colors of the paint demo, each with the key that picks it.
const PAINT_COLORS: [(char, u32); 4] = [
    ('r', 0xff0000),
    ('g', 0x00ff00),
    ('b', 0x0000ff),
    ('w', 0xffffff),
];

fn paint_color(key: char) -> Option<u32> {
    PAINT_COLORS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, c)| *c)
}

// Where the button of the i-th color is: the buttons stand in a row
// along the top of the screen.
fn paint_button_rect(i: usize) -> Option<Rect> {
    Rect::new(8 + 40 * i as i64, 8, 32, 32)
}

// The color of the button at (x, y), if there is a button there.
fn paint_color_at(x: i64, y: i64) -> Option<u32> {
    PAINT_COLORS.iter().enumerate().find_map(|(i, (_, c))| {
        paint_button_rect(i)?.contains_point(x, y).then_some(*c)
    })
}

// Draws a button for every color. The one of the color in use is
// drawn pressed.
fn draw_paint_buttons<T: Bitmap>(buf: &mut T, color: u32) {
    for (i, (_, c)) in PAINT_COLORS.iter().enumerate() {
        if let Some(r) = paint_button_rect(i) {
            let is_pressed = *c == color;
            let _ =
                draw_button(buf, r.x(), r.y(), r.w(), r.h(), *c, is_pressed);
        }
    }
}

// Draws a part of a stroke as draw_stroke() does, except a part that
// starts or ends on a button: that part would paint over the button.
fn draw_stroke_off_buttons<T: Bitmap>(
    buf: &mut T,
    color: u32,
    prev: MouseEvent,
    curr: MouseEvent,
) {
    let on_button =
        |e: MouseEvent| paint_color_at(e.position.x, e.position.y).is_some();
    if !on_button(prev) && !on_button(curr) {
        draw_stroke(buf, color, prev, curr);
    }
}

async fn demo_paint_task() -> Result<()> {
    info!("Hold the left button to draw.");
    info!("Click a button or press r, g, b or w to pick a color.");
    info!("Press q to quit.");
    let mut color = 0xffffff;
    // The color that the buttons show as the one in use.
    let mut shown_color = None;
    let mut prev = GLOBAL_INPUT_MANAGER.current_mouse_state();
    loop {
        while let Some(k) = GLOBAL_INPUT_MANAGER.pop_key_input() {
            match k {
                KeyInput::Down(KeyEvent::Char('q')) => return Ok(()),
                KeyInput::Down(KeyEvent::Char(c)) => {
                    color = paint_color(c).unwrap_or(color);
                }
                _ => {}
            }
        }
        let curr = GLOBAL_INPUT_MANAGER.current_mouse_state();
        let on_button = paint_color_at(curr.position.x, curr.position.y);
        if let (Some(c), true) = (on_button, curr.button.l()) {
            color = c;
        }
        if shown_color != Some(color) {
            draw_paint_buttons(&mut *GLOBAL_VRAM.lock(), color);
            shown_color = Some(color);
        }
        draw_stroke_off_buttons(&mut *GLOBAL_VRAM.lock(), color, prev, curr);
        prev = curr;
        sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(test)]
mod paint_tests {
    use super::draw_paint_buttons;
    use super::draw_stroke;
    use super::draw_stroke_off_buttons;
    use super::paint_button_rect;
    use super::paint_color;
    use super::paint_color_at;
    use super::PAINT_COLORS;
    use crate::bitmap::BitmapBuffer;
    use crate::graphics::Bitmap;
    use crate::input::MouseButtonState;
    use crate::input::MouseEvent;
    use crate::input::PointerPosition;

    const COLOR: u32 = 0xffffff;

    fn mouse(l: bool, x: i64, y: i64) -> MouseEvent {
        MouseEvent {
            button: MouseButtonState::from_lrc(l, false, false),
            position: PointerPosition::from_xy(x, y),
        }
    }

    fn count_drawn(buf: &mut BitmapBuffer) -> usize {
        let mut n = 0;
        for y in 0..buf.height() {
            for x in 0..buf.width() {
                if buf.pixel_at_mut(x, y).copied() == Some(COLOR) {
                    n += 1;
                }
            }
        }
        n
    }

    #[test_case]
    fn stroke_joins_two_samples_while_the_button_is_held() {
        let mut buf = BitmapBuffer::new(8, 8, 8);
        draw_stroke(&mut buf, COLOR, mouse(true, 1, 2), mouse(true, 5, 2));
        // The far end is left for the next part of the stroke to draw.
        for x in 1..5 {
            assert_eq!(buf.pixel_at_mut(x, 2).copied(), Some(COLOR));
        }
        assert_eq!(count_drawn(&mut buf), 4);
    }

    #[test_case]
    fn keys_pick_the_primary_colors_and_white() {
        assert_eq!(paint_color('r'), Some(0xff0000));
        assert_eq!(paint_color('g'), Some(0x00ff00));
        assert_eq!(paint_color('b'), Some(0x0000ff));
        assert_eq!(paint_color('w'), Some(0xffffff));
        assert_eq!(paint_color('x'), None);
    }

    #[test_case]
    fn each_button_gives_its_own_color() {
        for (i, (_, color)) in PAINT_COLORS.iter().enumerate() {
            let r = paint_button_rect(i).unwrap();
            let (x, y) = (r.x() + r.w() / 2, r.y() + r.h() / 2);
            assert_eq!(paint_color_at(x, y), Some(*color));
        }
        // Between the first two buttons, and below the row.
        assert_eq!(paint_color_at(8 + 32 + 4, 8 + 16), None);
        assert_eq!(paint_color_at(8 + 16, 8 + 32 + 4), None);
    }

    #[test_case]
    fn only_the_button_of_the_color_in_use_is_drawn_pressed() {
        let mut buf = BitmapBuffer::new(200, 48, 200);
        draw_paint_buttons(&mut buf, 0x00ff00);
        for (i, (_, color)) in PAINT_COLORS.iter().enumerate() {
            let r = paint_button_rect(i).unwrap();
            let (x, y) = (r.x() + r.w() / 2, r.y() + r.h() / 2);
            assert_eq!(buf.pixel_at_mut(x, y).copied(), Some(*color));
            // The top edge of a pressed button is dark.
            let edge = if *color == 0x00ff00 {
                0x000000
            } else {
                0xffffff
            };
            assert_eq!(buf.pixel_at_mut(x, r.y()).copied(), Some(edge));
        }
    }

    #[test_case]
    fn stroke_is_not_drawn_from_a_button_or_onto_a_button() {
        let r = paint_button_rect(0).unwrap();
        let on = mouse(true, r.x() + 4, r.y() + 4);
        let below = mouse(true, r.x() + 4, r.y() + r.h() + 4);
        let aside = mouse(true, r.x() + 8, r.y() + r.h() + 4);
        for (prev, curr) in [(on, below), (below, on), (on, on)] {
            let mut buf = BitmapBuffer::new(200, 48, 200);
            draw_stroke_off_buttons(&mut buf, COLOR, prev, curr);
            assert_eq!(count_drawn(&mut buf), 0);
        }
        let mut buf = BitmapBuffer::new(200, 48, 200);
        draw_stroke_off_buttons(&mut buf, COLOR, below, aside);
        assert_eq!(count_drawn(&mut buf), 4);
    }

    #[test_case]
    fn stroke_is_not_drawn_unless_the_button_is_held_throughout() {
        for (prev, curr) in [(false, true), (true, false), (false, false)] {
            let mut buf = BitmapBuffer::new(8, 8, 8);
            draw_stroke(&mut buf, COLOR, mouse(prev, 1, 2), mouse(curr, 5, 2));
            assert_eq!(count_drawn(&mut buf), 0);
        }
    }
}

pub fn run_cmd_demo(args: &[&str]) -> Result<()> {
    let subcmd = *args.get(1).unwrap_or(&"");
    match subcmd {
        "mouse" => spawn_global(demo_mouse_event_inject_task()),
        "button" => spawn_global(demo_button_task()),
        "paint" => run_in_foreground(demo_paint_task()),
        _ => {
            info!("Usage:");
            info!("- demo mouse");
            info!("- demo button");
            info!("- demo paint");
        }
    }
    Ok(())
}

#[test_case]
fn key_inputs_reach_the_console_as_down_and_up() {
    let mut con = Console::default();
    con.handle_key_input(KeyInput::Down(KeyEvent::ShiftLeft));
    assert!(con.shift_is_pressed);
    con.handle_key_input(KeyInput::Up(KeyEvent::ShiftLeft));
    assert!(!con.shift_is_pressed);
    con.handle_key_input(KeyInput::Down(KeyEvent::Char('a')));
    con.handle_key_input(KeyInput::Up(KeyEvent::Char('a')));
    assert_eq!(con.input_buf, "a");
}

#[cfg(test)]
mod foreground_tests {
    use super::*;
    use crate::executor::block_on;

    #[test_case]
    fn foreground_job_takes_the_keys_until_it_ends() {
        block_on(async {
            let mut con = Console::default();
            for c in "demo paint".chars() {
                let k = KeyInput::Down(KeyEvent::Char(c));
                handle_key_input(&mut con, k).await;
            }
            // Typed while the command starts: x and q are for the
            // paint demo, which ends at q, and z is for the Console.
            for c in "xqz".chars() {
                GLOBAL_INPUT_MANAGER
                    .push_key_input(KeyInput::Down(KeyEvent::Char(c)));
            }
            handle_key_input(&mut con, KeyInput::Down(KeyEvent::Enter)).await;
            assert!(!has_foreground_job());
            assert_eq!(con.input_buf, "");
            let z = KeyInput::Down(KeyEvent::Char('z'));
            assert_eq!(GLOBAL_INPUT_MANAGER.pop_key_input(), Some(z));
            assert_eq!(GLOBAL_INPUT_MANAGER.pop_key_input(), None);
            Ok(())
        })
        .unwrap();
    }
}

#[test_case]
fn cr_lf_and_crlf_trigger_enter_exactly_once() {
    let mut con = Console::default();
    // A lone CR triggers Enter.
    assert!(matches!(
        con.normalize_newline(KeyEvent::Char('\r')),
        Some(KeyEvent::Enter)
    ));
    // The LF right after the CR (CRLF) is dropped.
    assert!(matches!(con.normalize_newline(KeyEvent::Char('\n')), None));
    // A lone LF triggers Enter.
    assert!(matches!(
        con.normalize_newline(KeyEvent::Char('\n')),
        Some(KeyEvent::Enter)
    ));
    // Ordinary characters pass through and reset the CR state.
    con.normalize_newline(KeyEvent::Char('\r'));
    assert!(matches!(
        con.normalize_newline(KeyEvent::Char('a')),
        Some(KeyEvent::Char('a'))
    ));
    assert!(matches!(
        con.normalize_newline(KeyEvent::Char('\n')),
        Some(KeyEvent::Enter)
    ));
}

#[cfg(test)]
mod line_edit_tests {
    use super::*;
    use crate::bitmap::BitmapBuffer;
    use crate::graphics::BitmapTextWriter;
    use crate::mutex::Mutex;
    use core::fmt::Write;

    fn console_with_ime() -> Console {
        set_ime_enabled(true);
        Console::default()
    }

    fn type_str(con: &mut Console, s: &str) {
        for c in s.chars() {
            con.handle_key_down(KeyEvent::Char(c));
        }
    }

    fn toggle_ime_with_ctrl_space(con: &mut Console) {
        con.handle_key_down(KeyEvent::CtrlLeft);
        con.handle_key_down(KeyEvent::Char(' '));
        con.handle_key_up(KeyEvent::CtrlLeft);
    }

    #[test_case]
    fn typed_chars_make_a_line_until_enter() {
        let mut con = Console::default();
        type_str(&mut con, "xyz");
        assert_eq!(con.input_buf, "xyz");
        // Enter prints the line, and the next line starts empty.
        con.handle_key_down(KeyEvent::Enter);
        assert_eq!(con.input_buf, "");
    }

    #[test_case]
    fn backspace_removes_the_last_char_of_the_line() {
        let mut con = Console::default();
        type_str(&mut con, "xyz\x08");
        assert_eq!(con.input_buf, "xy");
        type_str(&mut con, "w");
        assert_eq!(con.input_buf, "xyw");
    }

    #[test_case]
    fn cursor_up_recalls_the_last_command() {
        let mut con = Console::default();
        // There is no command to recall yet.
        type_str(&mut con, "x");
        con.handle_key_down(KeyEvent::CursorUp);
        assert_eq!(con.input_buf, "x");
        con.handle_key_down(KeyEvent::Enter);
        type_str(&mut con, "y");
        con.handle_key_down(KeyEvent::CursorUp);
        assert_eq!(con.input_buf, "x");
        // The line that was being typed is kept in its place.
        con.handle_key_down(KeyEvent::CursorUp);
        assert_eq!(con.input_buf, "y");
    }

    #[test_case]
    fn romaji_becomes_kana_as_it_is_typed() {
        // (keys, the line that they make)
        let cases = [
            ("aiueo", "あいうえお"),
            ("kakikukeko", "かきくけこ"),
            ("yayuyo", "やゆよ"),
            ("gagigugego", "がぎぐげご"),
            ("papipupepo", "ぱぴぷぺぽ"),
            ("kyou", "きょう"),
        ];
        for (keys, line) in cases {
            let mut con = Console::default();
            toggle_ime_with_ctrl_space(&mut con);
            type_str(&mut con, keys);
            toggle_ime_with_ctrl_space(&mut con);
            assert_eq!(con.input_buf, line, "keys: {keys:?}");
        }
    }

    #[test_case]
    fn ctrl_space_turns_the_ime_on_and_off() {
        let mut con = Console::default();
        type_str(&mut con, "ka");
        toggle_ime_with_ctrl_space(&mut con);
        type_str(&mut con, "ka");
        toggle_ime_with_ctrl_space(&mut con);
        // Without Ctrl, a space is a space.
        type_str(&mut con, " ka");
        assert_eq!(con.input_buf, "kaか ka");
    }

    #[test_case]
    fn enter_commits_pending_before_running_command() {
        let mut con = console_with_ime();
        type_str(&mut con, "a");
        assert_eq!(con.input_buf, "");
        assert_eq!(con.ime.pending(), "あ");
        con.handle_key_down(KeyEvent::Enter);
        assert_eq!(con.input_buf, "あ");
        assert_eq!(con.ime.pending(), "");
        // Nothing pending: this Enter runs the line as a command.
        con.handle_key_down(KeyEvent::Enter);
        assert_eq!(con.input_buf, "");
        assert_eq!(con.prev_cmd.as_deref(), Some("あ"));
        set_ime_enabled(false);
    }

    #[test_case]
    fn deleting_last_pending_char_keeps_committed_text() {
        let mut con = console_with_ime();
        con.input_buf = String::from("A");
        type_str(&mut con, "a");
        type_str(&mut con, "\x08");
        assert_eq!(con.input_buf, "A");
        assert_eq!(con.ime.pending(), "");
        type_str(&mut con, "\x08");
        assert_eq!(con.input_buf, "");
        set_ime_enabled(false);
    }

    #[test_case]
    fn cursor_up_without_history_preserves_pending() {
        let mut con = console_with_ime();
        type_str(&mut con, "a");
        con.handle_key_down(KeyEvent::CursorUp);
        assert_eq!(con.input_buf, "");
        assert_eq!(con.ime.pending(), "あ");
        set_ime_enabled(false);
    }

    #[test_case]
    fn cursor_up_commits_pending_then_recalls() {
        let mut con = console_with_ime();
        con.prev_cmd = Some(String::from("time"));
        con.input_buf = String::from("A");
        type_str(&mut con, "a");
        con.handle_key_down(KeyEvent::CursorUp);
        assert_eq!(con.input_buf, "time");
        assert_eq!(con.prev_cmd.as_deref(), Some("Aあ"));
        assert_eq!(con.ime.pending(), "");
        set_ime_enabled(false);
    }

    #[test_case]
    fn disabling_ime_commits_pending() {
        // Via Ctrl+Space, which the Console handles itself.
        let mut con = console_with_ime();
        type_str(&mut con, "a");
        toggle_ime_with_ctrl_space(&mut con);
        assert!(!is_ime_enabled());
        assert_eq!(con.input_buf, "あ");
        assert_eq!(con.ime.pending(), "");
        // Via the `ime off` command, which the Console only notices on
        // the next key.
        set_ime_enabled(true);
        type_str(&mut con, "i");
        run_cmd("ime off").unwrap();
        type_str(&mut con, "B");
        assert_eq!(con.input_buf, "あいB");
        assert_eq!(con.ime.pending(), "");
    }

    #[test_case]
    fn enabling_ime_does_not_import_committed_text() {
        set_ime_enabled(false);
        let mut con = Console::default();
        type_str(&mut con, "A");
        toggle_ime_with_ctrl_space(&mut con);
        assert!(is_ime_enabled());
        assert_eq!(con.ime.pending(), "");
        type_str(&mut con, "a");
        assert_eq!(con.input_buf, "A");
        assert_eq!(con.ime.pending(), "あ");
        set_ime_enabled(false);
    }

    #[test_case]
    fn sentence_is_built_from_committed_phrases() {
        let mut con = console_with_ime();
        for phrase in ["kyouno ", "tennkiha ", "amedesu "] {
            type_str(&mut con, phrase);
            con.handle_key_down(KeyEvent::Enter);
        }
        assert_eq!(con.input_buf, "今日の天気は雨です");
        assert_eq!(con.ime.pending(), "");
        set_ime_enabled(false);
    }

    #[test_case]
    fn name_sentence_is_built_from_committed_phrases() {
        let mut con = console_with_ime();
        for phrase in ["watasino ", "namaeha ", "nakanodesu "] {
            type_str(&mut con, phrase);
            con.handle_key_down(KeyEvent::Enter);
        }
        assert_eq!(con.input_buf, "私の名前は中野です");
        assert_eq!(con.ime.pending(), "");
        set_ime_enabled(false);
    }

    #[test_case]
    fn homophone_sentence_is_built_by_choosing_candidates() {
        // Each phrase reads きしゃ; the extra Spaces pick the 1st, 2nd,
        // 3rd, and 4th candidate in turn.
        let mut con = console_with_ime();
        for phrase in ["kisyano ", "kisyaga  ", "kisyade   ", "kisyasita    "] {
            type_str(&mut con, phrase);
            con.handle_key_down(KeyEvent::Enter);
        }
        assert_eq!(con.input_buf, "貴社の記者が汽車で帰社した");
        assert_eq!(con.ime.pending(), "");
        set_ime_enabled(false);
    }

    #[test_case]
    fn shift_space_and_cursor_keys_move_between_candidates() {
        let mut con = console_with_ime();
        type_str(&mut con, "kisya ");
        assert_eq!(con.ime.pending(), "貴社");
        con.handle_key_down(KeyEvent::CursorRight);
        assert_eq!(con.ime.pending(), "記者");
        con.handle_key_down(KeyEvent::CursorDown);
        assert_eq!(con.ime.pending(), "汽車");
        con.handle_key_down(KeyEvent::CursorLeft);
        assert_eq!(con.ime.pending(), "記者");
        // Up moves back through the candidates rather than recalling
        // history while a conversion is in progress.
        con.prev_cmd = Some(String::from("time"));
        con.handle_key_down(KeyEvent::CursorUp);
        assert_eq!(con.ime.pending(), "貴社");
        assert_eq!(con.input_buf, "");
        // Shift+Space goes back too, wrapping around to the last
        // candidate, the katakana.
        con.handle_key_down(KeyEvent::ShiftLeft);
        con.handle_key_down(KeyEvent::Char(' '));
        con.handle_key_up(KeyEvent::ShiftLeft);
        assert_eq!(con.ime.pending(), "キシャ");
        // Plain Space still goes forward.
        type_str(&mut con, " ");
        assert_eq!(con.ime.pending(), "貴社");
        set_ime_enabled(false);
    }

    #[test_case]
    fn candidate_page_holds_three_and_follows_the_selection() {
        let all: Vec<String> = ["a", "b", "c", "d"]
            .iter()
            .map(|s| String::from(*s))
            .collect();
        assert_eq!(candidate_page(&all, 0), (&all[..3], 0));
        assert_eq!(candidate_page(&all, 2), (&all[..3], 2));
        assert_eq!(candidate_page(&all, 3), (&all[3..], 0));
    }

    #[test_case]
    fn candidate_window_comes_back_to_the_top_of_the_console() {
        // A screen of 800 pixels, of which the console has the 12
        // lines at the bottom: from y = 608 to the line at y = 784.
        assert_eq!(candidate_window_y(608, 800, 608), 624);
        assert_eq!(candidate_window_y(768, 800, 608), 784);
        assert_eq!(candidate_window_y(784, 800, 608), 608);
        // A console that has the whole screen.
        assert_eq!(candidate_window_y(784, 800, 0), 0);
    }

    #[test_case]
    fn candidate_window_is_shown_only_while_converting() {
        let mut con = console_with_ime();
        type_str(&mut con, "ame");
        assert!(con.candidate_window.is_none());
        type_str(&mut con, " ");
        assert!(con.candidate_window.is_some());
        // Backspace cancels the conversion and takes the window down.
        type_str(&mut con, "\x08");
        assert!(con.candidate_window.is_none());
        type_str(&mut con, " ");
        assert!(con.candidate_window.is_some());
        // So does committing.
        con.handle_key_down(KeyEvent::Enter);
        assert!(con.candidate_window.is_none());
        set_ime_enabled(false);
    }

    #[test_case]
    fn unchanged_line_produces_no_output() {
        let line = styled_line("A", "あ");
        assert_eq!(encode_line_diff(&line, &line), "");
        assert_eq!(encode_line_diff(&[], &[]), "");
    }

    #[test_case]
    fn committing_same_text_requires_redraw() {
        // Same chars, but the underline has to go: not a no-op.
        let pending = styled_line("", "今日");
        let committed = styled_line("今日", "");
        assert_ne!(encode_line_diff(&pending, &committed), "");
    }

    #[test_case]
    fn cell_width_matches_bitmap_writer() {
        assert_eq!(glyph_cells('A'), 1);
        assert_eq!(glyph_cells('日'), 2);
        assert_eq!(glyph_cells('\u{3000}'), 2);
        assert_eq!(glyph_cells('ぃ'), 2);
        // U+FFFF is a noncharacter, so no font has a glyph for it.
        assert_eq!(glyph_cells('\u{FFFF}'), 0);
    }

    #[test_case]
    fn shrinking_pending_clears_old_tail() {
        // Two cells of い are backed over, blanked, and backed over
        // again; nothing new is drawn.
        assert_eq!(
            encode_line_diff(&styled_line("", "あい"), &styled_line("", "あ")),
            "\x1b[24m\x08\x08  \x08\x08"
        );
    }

    #[test_case]
    fn commit_redraw_matches_plain_text_pixels() {
        let pending = styled_line("", "今日");
        let committed = styled_line("今日", "");
        let redrawn = Mutex::new(BitmapBuffer::new(64, 16, 64));
        let mut writer = BitmapTextWriter::new(&redrawn);
        writer.write_str(&encode_line_diff(&[], &pending)).unwrap();
        writer
            .write_str(&encode_line_diff(&pending, &committed))
            .unwrap();
        let plain = Mutex::new(BitmapBuffer::new(64, 16, 64));
        BitmapTextWriter::new(&plain).write_str("今日").unwrap();
        assert_eq!(*redrawn.lock(), *plain.lock());
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    #[test_case]
    fn readelf_takes_only_elf_files() {
        assert!(run_cmd_readelf(&["readelf", "retcode"]).is_ok());
        assert!(run_cmd_readelf(&["readelf", "hello.txt"]).is_err());
        assert!(run_cmd_readelf(&["readelf"]).is_err());
    }
}
