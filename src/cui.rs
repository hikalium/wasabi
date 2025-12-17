extern crate alloc;

use crate::keyboard::KeyEvent;
use crate::print;
use crate::println;
use crate::warn;
use alloc::string::String;
use core::mem::swap;

#[derive(Default)]
pub struct Console {
    prev_cmd: Option<String>,
    input_buf: String,
}
impl Console {
    pub fn handle_key_down(&mut self, e: KeyEvent) {
        match e {
            KeyEvent::Char('\x08') => {
                // On an empty line there is nothing to erase: the cursor
                // must not move back over the text before the line.
                if self.input_buf.pop().is_some() {
                    print!("\x08");
                }
            }
            KeyEvent::Char(c) => {
                self.input_buf.push(c);
                print!("{c}");
            }
            KeyEvent::CursorUp => {
                if let Some(prev_cmd) = self.prev_cmd.as_mut() {
                    swap(prev_cmd, &mut self.input_buf);
                    print!("\n{}", self.input_buf);
                }
            }
            KeyEvent::Enter => {
                println!("\n{}", self.input_buf);
                let mut prev_cmd = String::new();
                swap(&mut prev_cmd, &mut self.input_buf);
                self.prev_cmd = Some(prev_cmd);
            }
            e => warn!("Unhandled input: {e:?}"),
        }
    }
}

#[cfg(test)]
mod line_edit_tests {
    use super::*;

    fn type_str(con: &mut Console, s: &str) {
        for c in s.chars() {
            con.handle_key_down(KeyEvent::Char(c));
        }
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
}
