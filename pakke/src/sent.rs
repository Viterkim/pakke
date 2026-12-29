use crate::Pak;
use alloc::vec::Vec;
use core::{fmt::Debug, ops::DerefMut};

/// [`encode`](crate::encode()) returns either `Vec<u8>` or `PakSecretBytes`. Borrow both as `&[u8]` in generic code.
pub trait SentBytes:
    DerefMut<Target = [u8]>
    + Pak
    + AsRef<[u8]>
    + Eq
    + PartialEq<[u8]>
    + Debug
    + Default
    + Clone
    + From<Vec<u8>>
    + Send
    + Sync
    + 'static
    + sealed::Sealed
{
    #[doc(hidden)]
    type And<O: SentBytes>: SentBytes;

    #[doc(hidden)]
    const SECRET: bool;

    #[doc(hidden)]
    fn from_vec(bytes: Vec<u8>) -> Self;

    #[doc(hidden)]
    fn as_vec(&mut self) -> &mut Vec<u8>;

    /// Wipe the returned `Vec` yourself if the message contains secrets.
    fn into_unwiped_vec(self) -> Vec<u8>;
}
mod sealed {
    pub trait Sealed {}
}
impl sealed::Sealed for Vec<u8> {}
impl SentBytes for Vec<u8> {
    type And<O: SentBytes> = O;

    const SECRET: bool = false;

    #[inline]
    fn from_vec(bytes: Vec<u8>) -> Self {
        bytes
    }

    #[inline]
    fn as_vec(&mut self) -> &mut Vec<u8> {
        self
    }

    #[inline]
    fn into_unwiped_vec(self) -> Vec<u8> {
        self
    }
}
#[cfg(feature = "zeroize")]
impl sealed::Sealed for crate::PakSecretBytes {}
#[cfg(feature = "zeroize")]
impl SentBytes for crate::PakSecretBytes {
    type And<O: SentBytes> = Self;

    const SECRET: bool = true;

    #[inline]
    fn from_vec(bytes: Vec<u8>) -> Self {
        bytes.into()
    }

    #[inline]
    fn as_vec(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }

    #[inline]
    fn into_unwiped_vec(self) -> Vec<u8> {
        Self::into_unwiped_vec(self)
    }
}

#[diagnostic::on_unimplemented(
    message = "a `{B}` isn't the buffer for this message",
    label = "`encode` gives this one a `{Self}`",
    note = "a message with a secret goes in a `PakSecretBytes`, all others in a `Vec<u8>`",
    note = "in a generic function say which one you want, `T: Encode<Bytes = Vec<u8>>`"
)]
pub trait FitsIn<B> {}
impl<B: SentBytes> FitsIn<B> for B {}

// The derive can't assume `Vec` means `alloc::vec::Vec`.
#[doc(hidden)]
pub type PlainBytes = Vec<u8>;

#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "there's a secret in `{T}`, so this field needs a mark",
    label = "put `#[pak(secret)]` above this field",
    note = "then `encode` gives you a `PakSecretBytes` for the type it's in too, and that one wipes itself"
)]
pub trait Unmarked<T: ?Sized> {}
impl<T: ?Sized> Unmarked<T> for Vec<u8> {}

#[doc(hidden)]
pub const fn check_unmarked<T, B: Unmarked<T>>() {}

#[cfg(feature = "zeroize")]
#[doc(hidden)]
#[track_caller]
pub const fn check_sent_as(secret: bool) {
    assert!(
        secret,
        "this field is a secret and its `as` sends it in the open, send it as something that's a secret itself like `Zeroizing<String>`"
    );
}
