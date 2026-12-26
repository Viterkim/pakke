use crate::{
    Encode, Failed, GetMax, Held, MaxLen, Most, Pak, PakError, Parts, Reader, Secret, Shape, Sink,
    Source, Within, Writer,
    buffer::{wipe, wipe_all},
    sealed::Sealed,
};
use alloc::vec::Vec;
use core::{
    fmt, mem,
    ops::{Deref, DerefMut},
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// The bytes of something with a secret in it. They're wiped when you drop them.
///
/// You can borrow the bytes as a `&[u8]` or send them in a field, there it has the same bytes as a
/// `Zeroizing<Vec<u8>>`.
#[derive(Default)]
pub struct PakSecretBytes(pub(super) Vec<u8>);
impl PakSecretBytes {
    pub fn new() -> Self {
        Self::default()
    }

    /// The plain bytes, and from here on nobody wipes them for you.
    pub fn into_unwiped_vec(mut self) -> Vec<u8> {
        mem::take(&mut self.0)
    }

    /// Appends bytes and wipes the old buffer when it has to grow.
    pub fn extend_from_slice(&mut self, more: &[u8]) {
        let length = self.0.len() + more.len();
        if length > self.0.capacity() {
            let mut next = Vec::with_capacity(length.max(self.0.capacity().saturating_mul(2)));
            next.extend_from_slice(&self.0);
            wipe_all(&mut self.0);
            self.0 = next;
        }
        self.0.extend_from_slice(more);
    }

    pub fn push(&mut self, byte: u8) {
        self.extend_from_slice(&[byte]);
    }

    /// Wipes the bytes and keeps the room for the next message.
    pub fn clear(&mut self) {
        wipe(&mut self.0);
        self.0.clear();
    }

    /// Without this one it's the `to_vec` of the slice, a plain copy of the secret, and rustc even suggests it.
    #[doc(hidden)]
    #[deprecated(
        note = "there's a secret in these bytes, so a copy is a `PakSecretBytes` too. Make your field one, or write `into_unwiped_vec()` when you wipe them yourself"
    )]
    pub fn to_vec(&self) -> Self {
        self.clone()
    }
}
impl Deref for PakSecretBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}
impl DerefMut for PakSecretBytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}
impl AsRef<[u8]> for PakSecretBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
impl<B: AsRef<[u8]> + ?Sized> PartialEq<B> for PakSecretBytes {
    fn eq(&self, other: &B) -> bool {
        self.0 == other.as_ref()
    }
}
impl Eq for PakSecretBytes {}
impl From<Vec<u8>> for PakSecretBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}
impl Clone for PakSecretBytes {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl fmt::Debug for PakSecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PakSecretBytes(..)")
    }
}
impl Zeroize for PakSecretBytes {
    fn zeroize(&mut self) {
        wipe_all(&mut self.0);
    }
}
impl Drop for PakSecretBytes {
    fn drop(&mut self) {
        if self.0.capacity() > 0 {
            wipe_all(&mut self.0);
        }
    }
}
impl ZeroizeOnDrop for PakSecretBytes {}

type Same = Zeroizing<Vec<u8>>;

impl Encode for PakSecretBytes {
    type Bytes = Self;

    const INLINE: usize = Same::INLINE;
    const STACK: usize = Same::STACK;
    const MAX_BYTES: usize = Same::MAX_BYTES;
    const MOST: Most = Same::MOST;
    const HANDWRITTEN: bool = false;
    const SECRET: bool = true;
    const ALIGN: usize = Same::ALIGN;

    fn name() -> &'static str {
        Same::name()
    }

    fn wipe(&mut self, _secret: bool) {
        self.zeroize();
    }

    fn wire_shape(shape: &mut impl Shape) {
        Same::wire_shape(shape);
    }

    fn open_shape(shape: &mut impl Shape) {
        Same::open_shape(shape);
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        Secret::<Vec<u8>>::put(&self.0, sink)
    }

    #[inline]
    fn put_open<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        self.0.put_in(sink)
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        self.put_in(writer)
    }
}
impl Pak for PakSecretBytes {
    fn parts(parts: &mut impl Parts) {
        Same::parts(parts);
    }

    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        Self::get_max(source, usize::MAX)
    }

    #[inline]
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        <Vec<u8>>::get_open(source).map(Self)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Self::get_from(reader).map_err(|failed| reader.why(failed))
    }
}
impl Sealed for PakSecretBytes {}
impl MaxLen for PakSecretBytes {
    const UNIT: &'static str = <Vec<u8>>::UNIT;
    const HELD: Held = Same::HELD;

    fn max_len_count(&self) -> usize {
        self.0.len()
    }

    fn count_in(reader: &mut Reader<'_>) -> Result<usize, PakError> {
        Same::count_in(reader)
    }

    fn count_open(reader: &mut Reader<'_>) -> Result<usize, PakError> {
        Same::count_open(reader)
    }
}
impl GetMax for PakSecretBytes {
    #[inline]
    fn get_max<'a, S: Source<'a>>(source: &mut S, max: usize) -> Result<Self, Failed> {
        let max = match max {
            usize::MAX => Within::ALL,
            max => Within::of::<Vec<u8>>(max),
        };
        Secret::<Vec<u8>>::get_max(source, max).map(Self)
    }
}
