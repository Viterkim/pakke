use crate::{
    Encode, Failed, Held, Most, Pak, PakError, Parts, Place, Shape, Sink, Slots, Source, Walk,
    Weight, decode, encode,
};
#[cfg(not(target_has_atomic = "ptr"))]
use alloc::rc::Rc as Shared;
use alloc::string::String;
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc as Shared;
use core::{
    fmt,
    hash::{Hash, Hasher},
    ops::Deref,
};

/// Pack a message once. Clones share the buffer returned by [`encode`](crate::encode()).
/// Mark the field `#[pak(secret)]` if `T` contains a secret. The last clone drops the
/// `PakSecretBytes` and wipes the buffer.
///
/// A received `PakBytes<T>` can hold any bytes. The field's `max_len` counts those bytes.
/// [`encode`](Self::encode) and [`decode`](Self::decode) check `T`'s own `max_len` and `max_items`.
///
/// [`encode_to_sign`](crate::encode_to_sign) includes the exact bytes you kept. Packing `T`
/// again can produce different bytes.
///
/// [`old_shape`](crate::old_shape()) lets you raise limits in `T`. It can't convert other changes
/// to `T`'s shape, even a rename with `#[pak(was = "old_name")]`.
pub struct PakBytes<T: Encode>(Shared<T::Bytes>);
impl<T: Encode> PakBytes<T> {
    #[track_caller]
    pub fn encode(value: &T) -> Result<Self, (PakError, String)> {
        encode(value).map(Self::from_bytes_unchecked)
    }

    /// Keep the bytes without trying to decode them or checking `T`'s limits.
    pub fn from_bytes_unchecked(bytes: T::Bytes) -> Self {
        Self(Shared::new(bytes))
    }
}
impl<T: Pak> PakBytes<T> {
    /// Decode once and keep the original bytes. Another type with the same fields can pass this check.
    #[track_caller]
    pub fn from_bytes(bytes: T::Bytes) -> Result<Self, (PakError, String)> {
        let mut value = decode::<T>(&bytes)?;
        if Self::SECRET {
            value.wipe(true);
        }

        Ok(Self::from_bytes_unchecked(bytes))
    }

    #[track_caller]
    pub fn decode(&self) -> Result<T, (PakError, String)> {
        decode(self)
    }
}
impl<T: Encode> Deref for PakBytes<T> {
    type Target = T::Bytes;

    fn deref(&self) -> &T::Bytes {
        &self.0
    }
}
impl<T: Encode> AsRef<[u8]> for PakBytes<T> {
    fn as_ref(&self) -> &[u8] {
        self
    }
}
impl<T: Encode> Clone for PakBytes<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T: Encode> PartialEq for PakBytes<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T: Encode> Eq for PakBytes<T> {}
impl<T: Encode<Bytes: Hash>> Hash for PakBytes<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}
impl<T: Encode> fmt::Debug for PakBytes<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PakBytes(..)")
    }
}

impl<T: Encode> Encode for PakBytes<T> {
    type Bytes = T::Bytes;

    const INLINE: usize = T::Bytes::INLINE;
    const STACK: usize = T::Bytes::STACK;
    const SLOTS: Slots = T::Bytes::SLOTS;
    const MOST: Most = T::Bytes::MOST;
    const PLACE: Place = T::Bytes::PLACE;
    const HELD: Held = T::Bytes::HELD;
    const SECRET: bool = <T::Bytes as Encode>::SECRET;

    fn wire_shape(shape: &mut impl Shape) {
        if Self::SECRET {
            shape.secret::<Self>();
        } else {
            Self::open_shape(shape);
        }
    }

    fn open_shape(shape: &mut impl Shape) {
        shape.pak_bytes::<T>();
    }

    fn columns(walk: &mut dyn Walk) {
        T::Bytes::columns(walk);
    }

    fn weigh(&self, weight: &mut Weight) {
        self.0.as_ref().weigh(weight);
    }

    fn initial_capacity(&self) -> usize {
        self.0.as_ref().initial_capacity()
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        self.0.as_ref().put_in(sink)
    }

    #[inline]
    fn put_open<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        self.0.as_ref().put_open(sink)
    }

    encode_data!();
}
impl<T: Encode> Pak for PakBytes<T> {
    fn parts(parts: &mut impl Parts) {
        T::Bytes::parts(parts);
    }

    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        T::Bytes::get_from(source).map(Self::from_bytes_unchecked)
    }

    #[inline]
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        T::Bytes::get_open(source).map(Self::from_bytes_unchecked)
    }

    decode_data!();
}
