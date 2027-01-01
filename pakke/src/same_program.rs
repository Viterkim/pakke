//! Encodes and decodes messages within one program, e.g. between a page and its worker.
//! Never use this for untrusted bytes because pakke skips `max_len` and `max_items`.

use super::{
    Message, Pak, PakError,
    encode::{self as root, encode_trusted},
    types::Budget,
};
use alloc::{string::String, vec::Vec};
use core::cell::Cell;

pub struct Sent {
    pub bytes: Vec<u8>,
    /// Wipe these bytes and any copies when this is true.
    pub secret: bool,
}

#[track_caller]
pub fn encode<T: Message + ?Sized>(value: &T) -> Result<Sent, (PakError, String)> {
    let (bytes, secret) = root::trusting(|| encode_trusted(value))?;
    Ok(Sent { bytes, secret })
}

#[track_caller]
pub fn decode<T: Pak>(bytes: &[u8]) -> Result<T, (PakError, String)> {
    Budget::with(|budget| {
        // A trusted message can be nested inside an untrusted one.
        let trusted = match budget.is_outermost() {
            true => &budget.trusted,
            false => &budget.trust_next,
        };
        trusting(trusted, || super::decode(bytes))
    })
}

pub fn trusting<R>(trusted: &Cell<bool>, run: impl FnOnce() -> R) -> R {
    struct Restore<'a> {
        trusted: &'a Cell<bool>,
        previous: bool,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.trusted.set(self.previous);
        }
    }

    let _restore = Restore {
        trusted,
        previous: trusted.replace(true),
    };
    run()
}
