use crate::sys::api::SystemApi;
use crate::sys::Api;
use core::fmt;

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::print::print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}

struct ConsoleWriter;
impl fmt::Write for ConsoleWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        Api::write_string(s);
        Ok(())
    }
}

pub fn print(args: fmt::Arguments) {
    let _ = fmt::write(&mut ConsoleWriter, args);
}

#[cfg(test)]
mod tests {
    use crate::sys::host::take_output;

    #[test]
    fn println_formats_and_ends_the_line() {
        print!("{}+{}", 1, 2);
        println!("={}", 3);
        println!();
        assert_eq!(take_output(), "1+2=3\n\n");
    }
}
