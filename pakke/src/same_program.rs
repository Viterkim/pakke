//! For two halves of one program, like a page and its worker. `max_len` is for bytes from strangers,
//! so in here it doesn't count. Everything else still does.

use super::{
    Message, Pak, PakError,
    encode::{self as root, encode_new},
    types::Budget,
};
use alloc::{string::String, vec::Vec};
use core::cell::Cell;

/// A message for the other half.
pub struct Sent {
    pub bytes: Vec<u8>,
    /// There's a secret in it, so whoever keeps a copy has to wipe it.
    pub secret: bool,
}

#[track_caller]
pub fn encode<T: Message + ?Sized>(value: &T) -> Result<Sent, (PakError, String)> {
    let (bytes, secret) = root::trusting(|| encode_new(value, true))?;
    Ok(Sent { bytes, secret })
}

#[track_caller]
pub fn decode<T: Pak>(bytes: &[u8]) -> Result<T, (PakError, String)> {
    Budget::with(|budget| {
        // In a handwritten type the message around it can be from a stranger.
        let trusted = match budget.is_idle() {
            true => &budget.trusted,
            false => &budget.trust_next,
        };
        trusting(trusted, || super::decode(bytes))
    })
}

/// Also puts it back when somebody's code panics in there.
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
