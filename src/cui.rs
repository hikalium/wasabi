extern crate alloc;

use crate::keyboard::KeyEvent;
use crate::print;
use crate::println;
use crate::warn;
use alloc::string::String;

#[derive(Default)]
pub struct Console {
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
            KeyEvent::Enter => {
                println!("\n{}", self.input_buf);
                self.input_buf.clear();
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
}
