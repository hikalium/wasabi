//! The system calls of WasabiOS.
pub mod api;

// An app for WasabiOS is built for the target x86_64-unknown-none,
// whose target_os is "none". Anything else is the machine that
// builds the apps, where the unit tests of this library run.
#[cfg(not(target_os = "none"))]
pub mod host;
#[cfg(target_os = "none")]
pub mod wasabi;
#[cfg(not(target_os = "none"))]
pub use host as os;
#[cfg(target_os = "none")]
pub use wasabi as os;

use api::SystemApi;
use core::fmt::Debug;
pub use os::Api;

/// What the main function of an app may return: nothing, the code to
/// end with, or a Result. This is to an app what
/// std::process::Termination is to a program with the standard
/// library.
pub trait MainReturn {
    /// Returns the code to end the app with. An error is printed
    /// first, since nothing can look at it once the app has ended.
    fn report(self) -> u64;
}
impl MainReturn for () {
    fn report(self) -> u64 {
        0
    }
}
impl MainReturn for u64 {
    fn report(self) -> u64 {
        self
    }
}
impl<E: Debug> MainReturn for Result<(), E> {
    fn report(self) -> u64 {
        match self {
            Ok(()) => 0,
            Err(e) => {
                crate::println!("Error: {e:?}");
                1
            }
        }
    }
}

/// Calls `main` and ends the app with what `main` returns.
pub fn run_main<T: MainReturn>(main: fn() -> T) -> ! {
    Api::exit(main().report())
}

/// Makes `main` the function that the app starts from. The OS jumps
/// to the function named `entry`, which has nowhere to return to: it
/// calls `main` and ends the app with what `main` returns.
#[macro_export]
macro_rules! entry_point {
    ($main:path) => {
        #[no_mangle]
        pub extern "C" fn entry() -> ! {
            $crate::sys::run_main($main)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use crate::sys::host::take_output;

    #[test]
    fn main_return_gives_the_exit_code() {
        assert_eq!(().report(), 0);
        assert_eq!(42u64.report(), 42);
        assert_eq!(Ok::<(), Error>(()).report(), 0);
        assert_eq!(take_output(), "");
        assert_eq!(Err::<(), _>(Error::Failed("No such file")).report(), 1);
        assert_eq!(take_output(), "Error: Failed(\"No such file\")\n");
    }
}
