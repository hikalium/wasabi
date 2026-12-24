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
pub use os::Api;

/// What the main function of an app may return: nothing, or the code
/// to end with.
pub trait MainReturn {
    fn as_exit_code(&self) -> u64;
}
impl MainReturn for () {
    fn as_exit_code(&self) -> u64 {
        0
    }
}
impl MainReturn for u64 {
    fn as_exit_code(&self) -> u64 {
        *self
    }
}

/// Calls `main` and ends the app with what `main` returns.
pub fn run_main<T: MainReturn>(main: fn() -> T) -> ! {
    Api::exit(main().as_exit_code())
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

    #[test]
    fn main_return_gives_the_exit_code() {
        assert_eq!(().as_exit_code(), 0);
        assert_eq!(42u64.as_exit_code(), 42);
    }
}
