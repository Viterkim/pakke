use crate::{
    Encode, Failed, Held, Most, Pak, PakError, Parts, Place, Reader, Secret, Shape, Sink, Source,
    Writer,
    buffer::{wipe, wipe_all},
};
use alloc::vec::Vec;
use core::{
    fmt, mem,
    ops::{Deref, DerefMut},
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Message bytes wiped on drop. Borrow as `&[u8]`.
///
/// As a field this encodes like `Zeroizing<Vec<u8>>`.
#[derive(Default)]
pub struct PakSecretBytes(pub(super) Vec<u8>);
impl PakSecretBytes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the bytes without wiping them. You have to wipe the returned `Vec` yourself.
    pub fn into_unwiped_vec(mut self) -> Vec<u8> {
        mem::take(&mut self.0)
    }

    /// Appends `more` and wipes the old buffer if the allocation grows.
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

    /// Wipes the bytes and keeps the allocation.
    pub fn clear(&mut self) {
        wipe(&mut self.0);
        self.0.clear();
    }

    // Otherwise rustc suggests the slice's `to_vec`, which creates an unwiped copy.
    #[doc(hidden)]
    #[deprecated(
        note = "`to_vec()` copies secret bytes into another `PakSecretBytes`. Use `PakSecretBytes` for the field, or call `into_unwiped_vec()` and wipe the bytes yourself"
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

type Wire = Zeroizing<Vec<u8>>;

impl Encode for PakSecretBytes {
    type Bytes = Self;

    const INLINE: usize = Wire::INLINE;
    const STACK: usize = Wire::STACK;
    const MAX_BYTES: usize = Wire::MAX_BYTES;
    const MOST: Most = Wire::MOST;
    const PLACE: Place = Wire::PLACE;
    const HELD: Held = Wire::HELD;
    const HANDWRITTEN: bool = false;
    const SECRET: bool = true;
    const ALIGN: usize = Wire::ALIGN;

    fn name() -> &'static str {
        Wire::name()
    }

    fn wipe(&mut self, _secret: bool) {
        self.zeroize();
    }

    fn wire_shape(shape: &mut impl Shape) {
        Wire::wire_shape(shape);
    }

    fn open_shape(shape: &mut impl Shape) {
        Wire::open_shape(shape);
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
        Wire::parts(parts);
    }

    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        Secret::<Vec<u8>>::get_wiped(source).map(Self)
    }

    #[inline]
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        <Vec<u8>>::get_open(source).map(Self)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Self::get_from(reader).map_err(|failed| reader.why(failed))
    }
}
