use super::{Encode, Failed, GetMax, Pak, Parts, Source};
#[cfg(feature = "zeroize")]
use super::{PakError, Piece, Reader, Secret, Writer, slot};
#[cfg(feature = "zeroize")]
use alloc::vec::Vec;
use core::{
    marker::PhantomData,
    mem,
    ops::{Deref, DerefMut},
};
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

pub struct Guard<'a, T> {
    value: &'a mut T,
    wipe: fn(&mut T, bool),
    #[cfg(feature = "zeroize")]
    zeroize: Option<fn(&mut T)>,
    secret: bool,
}
impl<'a, T> Guard<'a, T> {
    pub fn new(value: &'a mut T, wipe: fn(&mut T, bool), secret: bool) -> Self {
        Self {
            value,
            wipe,
            #[cfg(feature = "zeroize")]
            zeroize: None,
            secret,
        }
    }

    pub fn disarm(self) {
        mem::forget(self);
    }
}
#[cfg(feature = "zeroize")]
impl<T: Wipe> Guard<'_, T> {
    pub fn protect(mut self) -> Self {
        if self.secret {
            self.zeroize = Some(T::zero);
        }
        self
    }
}
impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        if cfg!(feature = "zeroize") {
            // Zeroize leaves the bytes that a small enum variant doesn't use, and `wipe` empties the list
            // before a handwritten type in it sees its own zeroize. So it takes both, in this order.
            #[cfg(feature = "zeroize")]
            if let Some(zeroize) = self.zeroize {
                zeroize(self.value);
            }
            (self.wipe)(self.value, self.secret);
        }
    }
}
impl<T> Deref for Guard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value
    }
}
impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value
    }
}

pub trait Fallback: Sized {
    fn protect(self) -> Self {
        self
    }
}
impl<T> Fallback for Guard<'_, T> {}

/// Reads one field. There can be a reference somewhere in its type that the derive didn't see, and then
/// it only has to be an error for somebody who decodes it.
///
/// `P` is what it's made of, see [`pieces`](crate::pieces).
pub struct Field<T, P = ()>(PhantomData<(T, P)>);
impl<T, P> Field<T, P> {
    pub const NEW: Self = Self(PhantomData);
}
impl<T: Pak, P> Field<T, P> {
    pub const READ: bool = true;

    #[cfg_attr(fast, inline(always))]
    pub fn pakke_read<'a, S: Source<'a>>(&self, source: &mut S) -> Result<T, Failed> {
        T::get_from(source)
    }

    /// The same without a method to look up.
    #[cfg_attr(fast, inline(always))]
    pub fn pakke_get<'a, S: Source<'a>>(source: &mut S) -> Result<T, Failed> {
        T::get_from(source)
    }

    pub fn pakke_part(parts: &mut impl Parts) {
        parts.part::<T>();
    }
}
impl<T: GetMax, P> Field<T, P> {
    #[cfg_attr(fast, inline(always))]
    pub fn pakke_read_max<'a, S: Source<'a>>(
        &self,
        source: &mut S,
        max: usize,
    ) -> Result<T, Failed> {
        T::get_max(source, max)
    }
}

/// One that's a secret itself can do without a `Zeroize`, [`FieldSecret`] takes the others.
#[cfg(feature = "zeroize")]
impl<T: Pak, P> Field<T, P> {
    pub fn pakke_read_secret<'a, S: Source<'a>>(
        &self,
        source: &mut S,
        max: usize,
    ) -> Result<T, Failed> {
        const { check_wiped(true, T::SECRET) };
        Secret::<Own<T>>::get_max(source, max).map(|own| own.0)
    }

    pub fn pakke_part_secret(&self, parts: &mut impl Parts) {
        parts.part::<T>();
    }
}

#[cfg(feature = "zeroize")]
pub trait FieldSecret<T> {
    fn pakke_read_secret<'a, S: Source<'a>>(&self, source: &mut S, max: usize)
    -> Result<T, Failed>;

    fn pakke_part_secret(&self, parts: &mut impl Parts);
}
#[cfg(feature = "zeroize")]
impl<T: Pak + Wipe, P> FieldSecret<T> for &Field<T, P> {
    fn pakke_read_secret<'a, S: Source<'a>>(
        &self,
        source: &mut S,
        max: usize,
    ) -> Result<T, Failed> {
        Secret::<T>::get_max(source, max)
    }

    fn pakke_part_secret(&self, parts: &mut impl Parts) {
        parts.part::<Secret<T>>();
    }
}

/// [`Secret`] asks for a `Zeroize`, and the `wipe` of a secret type already does all of it.
#[cfg(feature = "zeroize")]
struct Own<T>(T);
#[cfg(feature = "zeroize")]
impl<T> Zeroize for Own<T> {
    fn zeroize(&mut self) {}
}
#[cfg(feature = "zeroize")]
impl<T: Encode> Encode for Own<T> {
    fn wipe(&mut self, secret: bool) {
        self.0.wipe(secret);
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        self.0.encode_data(writer)
    }
}
#[cfg(feature = "zeroize")]
impl<T: Pak> Pak for Own<T> {
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        T::get_open(source).map(Self)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        T::decode_data(reader).map(Self)
    }
}

/// From a `&[T]` nobody hears that it's the `T` that can't be sent.
pub const fn check_sent<T: Encode>() {}

/// What [`Field`] does with a type that isn't [`Pak`].
pub trait SentOnly<T>: Sized {
    const READ: bool = false;

    const ERROR: Failed = panic!(
        "pakke can only send this type and not read it. When it borrows, read into one with `String` for `&str`, `Vec<T>` for `&[T]` and `T` for `&T`. When it's handwritten, it needs an `impl Pak` too"
    );

    fn pakke_read<'a, S: Source<'a>>(&self, _: &mut S) -> Result<T, Failed> {
        Err(Self::ERROR)
    }

    fn pakke_read_max<'a, S: Source<'a>>(&self, _: &mut S, _: usize) -> Result<T, Failed> {
        Err(Self::ERROR)
    }

    fn pakke_get<'a, S: Source<'a>>(_: &mut S) -> Result<T, Failed> {
        Err(Self::ERROR)
    }

    fn pakke_part(_: &mut impl Parts) {}

    fn pakke_read_secret<'a, S: Source<'a>>(&self, _: &mut S, _: usize) -> Result<T, Failed> {
        Err(Self::ERROR)
    }

    fn pakke_part_secret(&self, _: &mut impl Parts) {}
}
impl<T, P> SentOnly<T> for Field<T, P> {}

/// Only when all of the pieces have a `Zeroize`. A row in a table goes the other way, those are never in a secret.
#[cfg(feature = "zeroize")]
pub trait FieldPieces<T> {
    fn pakke_read<'a, S: Source<'a>>(&self, source: &mut S) -> Result<T, Failed>;

    fn pakke_read_max<'a, S: Source<'a>>(&self, source: &mut S, max: usize) -> Result<T, Failed>
    where
        T: GetMax;

    fn pakke_read_secret<'a, S: Source<'a>>(&self, source: &mut S, max: usize)
    -> Result<T, Failed>;
}
#[cfg(feature = "zeroize")]
impl<T: Pak + Wipe, P: Piece<Value = T>> FieldPieces<T> for &&Field<T, P> {
    fn pakke_read<'a, S: Source<'a>>(&self, source: &mut S) -> Result<T, Failed> {
        match source.plain() {
            Some(reader) if reader.is_secret() => P::get(reader, usize::MAX),
            Some(_) | None => T::get_from(source),
        }
    }

    fn pakke_read_max<'a, S: Source<'a>>(&self, source: &mut S, max: usize) -> Result<T, Failed>
    where
        T: GetMax,
    {
        match source.plain() {
            Some(reader) if reader.is_secret() => P::get(reader, max),
            Some(_) | None => T::get_max(source, max),
        }
    }

    fn pakke_read_secret<'a, S: Source<'a>>(
        &self,
        source: &mut S,
        max: usize,
    ) -> Result<T, Failed> {
        Secret::<T>::get_pieces::<P, S>(source, max)
    }
}

/// `wipe` doesn't know about a handwritten type that has its own `Zeroize`.
#[cfg(feature = "zeroize")]
pub trait FieldList<T> {
    fn pakke_read<'a, S: Source<'a>>(&self, source: &mut S) -> Result<Vec<T>, Failed> {
        self.pakke_read_max(source, usize::MAX)
    }

    fn pakke_read_max<'a, S: Source<'a>>(
        &self,
        source: &mut S,
        max: usize,
    ) -> Result<Vec<T>, Failed>;
}
#[cfg(feature = "zeroize")]
impl<T: Pak> FieldList<T> for &Field<Vec<T>>
where
    Vec<T>: Wipe,
{
    fn pakke_read_max<'a, S: Source<'a>>(
        &self,
        source: &mut S,
        max: usize,
    ) -> Result<Vec<T>, Failed> {
        let wipe = if source.is_secret() {
            |values: &mut Vec<T>, _| {
                values.zero();
                values.wipe(true);
            }
        } else {
            Encode::wipe
        };
        source.list(max, const { slot::<T>() }, wipe)
    }
}

/// Only there to say what's wrong when somebody decodes a type with a reference in it. The lifetime
/// keeps rustc from checking it before that, and with a number of its own `&'a str` isn't mixed up with
/// the `&'b str` next to it.
pub trait Readable<'x, const FIELD: usize> {}
impl<T: Pak, const FIELD: usize> Readable<'_, FIELD> for T {}

/// Stands in for a skipped field, one without a `Default` has nothing.
pub struct Blank<T>(PhantomData<T>);
impl<T: Default> Blank<T> {
    pub fn make() -> Option<T> {
        Some(T::default())
    }
}
pub trait NoBlank<T> {
    fn make() -> Option<T> {
        None
    }
}
impl<T> NoBlank<T> for Blank<T> {}

/// Whether we can wipe a field of a type that's a secret.
#[cfg(feature = "zeroize")]
pub struct Wiped<T>(PhantomData<T>);
#[cfg(feature = "zeroize")]
impl<T: Wipe> Wiped<T> {
    pub const WIPED: bool = true;
}
#[cfg(feature = "zeroize")]
pub trait NotZeroize {
    const WIPED: bool;
}
#[cfg(feature = "zeroize")]
impl<T: Encode> NotZeroize for Wiped<T> {
    const WIPED: bool = T::SECRET || T::BORROWS;
}

/// What only gets sent is never ours to wipe.
#[cfg(feature = "zeroize")]
#[track_caller]
pub const fn check_wiped(read: bool, wiped: bool) {
    assert!(
        wiped || !read,
        "pakke has to wipe everything in a secret and it can't wipe this type, put `#[derive(Zeroize)]` on it or on what's in it, or send it next to the secret"
    );
}

/// If a type has `#[pak(secret)]` on it. `as` turns it into another one, and that one doesn't.
#[cfg(feature = "zeroize")]
pub struct Hides<T: ?Sized>(PhantomData<T>);
#[cfg(feature = "zeroize")]
impl<T: Encode> Hides<T> {
    pub const HIDES: bool = T::SECRET;
}
#[cfg(feature = "zeroize")]
pub trait Open {
    const HIDES: bool = false;
}
#[cfg(feature = "zeroize")]
impl<T: ?Sized> Open for Hides<T> {}

#[cfg(feature = "zeroize")]
#[track_caller]
pub const fn check_open(hides: bool) {
    assert!(
        !hides,
        "this type is a secret and `as` would send it in the open, leave the `as` out because it has its own `Pak`"
    );
}

/// `Zeroize`, but the error says why we want it.
#[cfg(feature = "zeroize")]
#[diagnostic::on_unimplemented(
    message = "pakke has to wipe everything in a secret and it can't wipe `{Self}`",
    label = "there's no `Zeroize` for this",
    note = "put `#[derive(Zeroize)]` on it when it's your own type, or send it next to the secret"
)]
pub trait Wipe {
    fn zero(&mut self);
}
#[cfg(feature = "zeroize")]
#[diagnostic::do_not_recommend]
impl<T: Zeroize> Wipe for T {
    fn zero(&mut self) {
        self.zeroize();
    }
}
