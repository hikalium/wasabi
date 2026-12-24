//! The error that the functions of this library return.

/// Why a function of this library has failed.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Error {
    Failed(&'static str),
}

pub type Result<T> = core::result::Result<T, Error>;
