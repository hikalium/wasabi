//! The arguments of an app: the words of the command line that
//! started it.
extern crate alloc;

use crate::error::Error;
use crate::error::Result;
use crate::sys::api::SystemApi;
use crate::sys::Api;
use alloc::vec::Vec;
use core::mem::size_of;
use core::str;

/// Takes a u64 off the front of `bytes`.
fn take_u64(bytes: &mut &[u8]) -> Result<u64> {
    if bytes.len() < size_of::<u64>() {
        return Err(Error::Failed("args: a number is cut off"));
    }
    let (number, rest) = bytes.split_at(size_of::<u64>());
    *bytes = rest;
    Ok(u64::from_le_bytes(number.try_into().expect("8 bytes")))
}

/// Reads the arguments out of the bytes that the OS has laid out.
///
/// The bytes start with their own number as a u64. Each argument
/// follows as its length as a u64 and its bytes. All the numbers are
/// little-endian. For example, the arguments ["zero", "one"] are 31
/// bytes: 31, 4, "zero", 3, "one".
pub fn deserialize_args(region: &[u8]) -> Result<Vec<&str>> {
    let mut rest = region;
    if take_u64(&mut rest)? != region.len() as u64 {
        return Err(Error::Failed("args: wrong size"));
    }
    let mut args = Vec::new();
    while !rest.is_empty() {
        let len = take_u64(&mut rest)? as usize;
        if len > rest.len() {
            return Err(Error::Failed("args: an argument is cut off"));
        }
        let (arg, next) = rest.split_at(len);
        let arg = str::from_utf8(arg)
            .or(Err(Error::Failed("args: not a string in UTF-8")))?;
        args.push(arg);
        rest = next;
    }
    Ok(args)
}

/// Returns the arguments of this app. The first one is the name that
/// the app was started with. There is none when the OS gave no
/// arguments, or gave bytes that cannot be read.
pub fn from_env() -> Vec<&'static str> {
    Api::get_args_region()
        .and_then(|region| deserialize_args(region).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bytes of the arguments ["zero", "one"]
    fn zero_one() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(31u64.to_le_bytes());
        bytes.extend(4u64.to_le_bytes());
        bytes.extend(b"zero");
        bytes.extend(3u64.to_le_bytes());
        bytes.extend(b"one");
        bytes
    }
    #[test]
    fn args_are_read_in_order() {
        assert_eq!(
            deserialize_args(&zero_one()),
            Ok(Vec::from(["zero", "one"]))
        );
        // No argument, and one argument that is empty
        assert_eq!(deserialize_args(&8u64.to_le_bytes()), Ok(Vec::new()));
        let mut empty = Vec::from(16u64.to_le_bytes());
        empty.extend(0u64.to_le_bytes());
        assert_eq!(deserialize_args(&empty), Ok(Vec::from([""])));
    }
    #[test]
    fn broken_bytes_are_refused() {
        let bytes = zero_one();
        // Cut off in a number, in an argument and after the size
        for len in [0, 7, 12, 18, 26, 30] {
            let mut cut = Vec::from(&bytes[..len]);
            if len >= 8 {
                cut[..8].copy_from_slice(&(len as u64).to_le_bytes());
            }
            assert!(deserialize_args(&cut).is_err(), "len = {len}");
        }
        // The size does not match the bytes.
        assert!(deserialize_args(&bytes[..30]).is_err());
        // Not UTF-8
        let mut not_utf8 = bytes.clone();
        not_utf8[16] = 0xff;
        assert!(deserialize_args(&not_utf8).is_err());
        assert!(deserialize_args(&bytes).is_ok());
    }
    #[test]
    fn there_are_no_args_on_the_host() {
        assert!(from_env().is_empty());
    }
}
