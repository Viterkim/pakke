//! For two halves of one program, like a page and its worker. They skip `max_len` and `max_items`, so never use this
//! for bytes from somebody else.

use super::{
    Message, Pak, PakError,
    encode::{self as root, encode_trusted},
    types::Budget,
};
use alloc::{string::String, vec::Vec};
use core::cell::Cell;

pub struct Sent {
    pub bytes: Vec<u8>,
    /// There's a secret in it, so whoever keeps a copy has to wipe it.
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
        // In a handwritten type the message around this one can be from a stranger, so don't trust that one too.
        let trusted = match budget.is_outermost() {
            true => &budget.trusted,
            false => &budget.trust_next,
        };
        trusting(trusted, || super::decode(bytes))
    })
}

pub fn trusting<R>(trusted: &Cell<bool>, run: impl FnOnce() -> R) -> R {
    struct Back<'a> {
        trusted: &'a Cell<bool>,
        before: bool,
    }
    impl Drop for Back<'_> {
        fn drop(&mut self) {
            self.trusted.set(self.before);
        }
    }

    let _back = Back {
        trusted,
        before: trusted.replace(true),
    };
    run()
}
