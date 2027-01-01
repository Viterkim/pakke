use super::{
    CALL_MEMORY, Encode, Failed, Fill, Guard, Pak, PakError, Sink, Source, impls::wrong_length,
    opaque_size,
};
use alloc::{boxed::Box, string::String, vec::Vec};
use arrayvec::ArrayVec;
use core::{
    error::Error,
    fmt::{Display, Write},
    marker::PhantomData,
    str::FromStr,
};
use er::*;

pub type Boxed = Box<dyn Error + Send + Sync>;

er_lib_callback! {
    #[diagnostic::on_unimplemented(
        message = "pakke can't use `{Self}` as an error",
        note = "wrap the value in a type whose conversion returns an `Error` or a `(YourError, String)` on failure",
        note = "for a generic type with an error pair, add `#[pak(bound = \"T: Display + FromStr<Err = (YourError, String)>\")]`"
    )]
    pub trait Reason;
}

pub fn send_vec<T, W: Encode, S: Sink>(
    sink: &mut S,
    values: &[T],
    size: usize,
    mut send: impl FnMut(&mut S, &T) -> Result<W, PakError>,
) -> Result<Vec<W>, PakError> {
    sink.charge(size.saturating_mul(values.len()));

    let mut sent = Vec::with_capacity(values.len());
    let mut guard = Guard::new(&mut sent, Encode::wipe, sink.is_secret());
    for value in values {
        guard.push(send(sink, value)?);
    }

    guard.disarm();
    Ok(sent)
}

pub fn read_vec<'a, T, W: Pak, S: Source<'a>>(
    source: &mut S,
    mut values: Vec<W>,
    wipe: fn(&mut Vec<T>, bool),
    mut read: impl FnMut(&mut S, W) -> Result<T, PakError>,
) -> Result<Vec<T>, PakError> {
    let secret = source.is_secret();
    // After `pop`, even a plain list can contain secret bytes in its spare capacity.
    let mut pending = Guard::new(&mut values, |values, _| values.wipe(true), secret);
    source
        .budget()
        .charge(opaque_size::<T>().saturating_mul(pending.len()))?;

    let mut result = Vec::new();
    Fill::reserve(&mut result, pending.len())?;
    let mut converted = Guard::new(&mut result, wipe, secret);
    pending.reverse();
    while let Some(value) = pending.pop() {
        converted.push(read(source, value)?);
    }

    converted.disarm();
    Ok(result)
}

pub fn send_array<T, W: Encode, S: Sink, const N: usize>(
    sink: &mut S,
    values: &[T; N],
    mut send: impl FnMut(&mut S, &T) -> Result<W, PakError>,
) -> Result<[W; N], PakError> {
    let mut sent = ArrayVec::new();
    let mut guard = Guard::new(&mut sent, wipe_all, sink.is_secret());
    for value in values {
        guard.push(send(sink, value)?);
    }

    guard.disarm();
    sent.into_inner().map_err(|_| wrong_length())
}

pub fn read_array<'a, T, W: Pak, S: Source<'a>, const N: usize>(
    source: &mut S,
    values: [W; N],
    wipe: fn(&mut ArrayVec<T, N>, bool),
    mut read: impl FnMut(&mut S, W) -> Result<T, PakError>,
) -> Result<[T; N], PakError> {
    let secret = source.is_secret();
    let mut values = ArrayVec::from(values);
    let mut pending = Guard::new(&mut values, wipe_all, secret);
    pending.reverse();

    let mut result = ArrayVec::new();
    let mut converted = Guard::new(&mut result, wipe, secret);
    while let Some(value) = pending.pop() {
        converted.push(read(source, value)?);
    }

    converted.disarm();
    result.into_inner().map_err(|_| wrong_length())
}

fn wipe_all<W: Encode, const N: usize>(values: &mut ArrayVec<W, N>, secret: bool) {
    values.iter_mut().for_each(|value| value.wipe(secret));
}

pub struct Owned<T: ?Sized>(PhantomData<T>);
impl<T> Owned<T> {
    pub const SIZE: usize = opaque_size::<T>();
}
pub trait Unsized {
    const SIZE: usize = opaque_size::<String>();
}
impl<T: ?Sized> Unsized for Owned<T> {}

pub const fn kept<W: Encode>(size: usize) -> usize {
    W::INLINE.saturating_sub(size)
}

pub const fn inline_size(size: usize) -> usize {
    if size > CALL_MEMORY {
        size
    } else {
        CALL_MEMORY
    }
}

pub fn charge<'a, T, W: Pak, S: Source<'a>>(source: &S, mut value: W) -> Result<W, PakError> {
    if let Err(error) = source
        .budget()
        .charge(const { kept::<W>(opaque_size::<T>()) })
    {
        value.wipe(true);
        return Err(error);
    }
    Ok(value)
}

#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}` as `{W}`",
    note = "for String, implement Display on `{Self}`",
    note = "for other types, implement `Into<{W}>` for `&{Self}` or `Clone + Into<{W}>` for `{Self}`. Use `#[pak(remote = ..)]` on a copy of the type to generate the conversion",
    note = "for a generic type, specify the bounds for converting `&{Self}` with `#[pak(bound = \"...\")]`. Use `T: Pak + Clone` if `From<&Thing<T>>` requires `T: Clone`, or `for<'a> &'a T: Into<{W}>, T: From<{W}>` if the field type is `T`"
)]
pub trait ToWire<W, const TEXT: bool, Kind = ()> {
    fn to_wire(&self) -> Result<W, PakError>;
}
impl<T: Display> ToWire<String, true> for T {
    fn to_wire(&self) -> Result<String, PakError> {
        #[cfg(not(feature = "zeroize"))]
        let mut text = String::new();
        // Reallocating a `String` can copy the secret without wiping the old buffer.
        #[cfg(feature = "zeroize")]
        let mut text = super::buffer::Text::default();

        if write!(text, "{self}").is_err() {
            return Err(PakError::new(
                "Display::fmt failed while converting the value to String",
            ));
        }

        #[cfg(feature = "zeroize")]
        let text = core::mem::take(&mut text.0);
        Ok(text)
    }
}
#[diagnostic::do_not_recommend]
impl<T: Clone + TryInto<W, Error: Reason<Kind, Err: Into<Boxed>>>, W, Kind> ToWire<W, false, Kind>
    for T
{
    fn to_wire(&self) -> Result<W, PakError> {
        self.clone().try_into().map_err(refused)
    }
}

#[diagnostic::on_unimplemented(
    message = "pakke can't read `{Self}` from `{W}`",
    note = "for String, implement FromStr on `{Self}`",
    note = "for other types, implement `TryFrom<{W}>` or `From<{W}>` for `{Self}`"
)]
pub trait FromWire<W, const TEXT: bool, Kind>: Sized {
    fn from_wire(value: W) -> Result<Self, PakError>;
}
impl<T: FromStr<Err: Reason<Kind, Err: Into<Boxed>>>, Kind> FromWire<String, true, Kind> for T {
    fn from_wire(text: String) -> Result<Self, PakError> {
        #[cfg(feature = "zeroize")]
        let text = zeroize::Zeroizing::new(text);

        text.parse().map_err(refused)
    }
}
impl<T: TryFrom<W, Error: Reason<Kind, Err: Into<Boxed>>>, W, Kind> FromWire<W, false, Kind> for T {
    fn from_wire(value: W) -> Result<Self, PakError> {
        T::try_from(value).map_err(refused)
    }
}

pub fn check<T, E: Reason<Kind, Err: Into<Boxed>>, Kind>(
    value: &T,
    check: impl FnOnce(&T) -> Result<(), E>,
) -> Result<(), PakError> {
    check(value).map_err(refused)
}

pub fn read_checked<'a, T: Pak, S: Source<'a>>(
    source: &S,
    mut value: T,
    checked: Result<(), PakError>,
) -> Result<T, Failed> {
    match checked {
        Ok(()) => Ok(value),
        Err(error) => {
            value.wipe(source.is_secret());
            Err(source.fail(error))
        }
    }
}

#[cold]
fn refused<Kind>(error: impl Reason<Kind, Err: Into<Boxed>>) -> PakError {
    let (error, report) = error.into_user_parts();
    PakError::refused(error.into(), report)
}

pub struct SendAs<'a, T, W>(&'a T, PhantomData<W>);
impl<'a, T, W> SendAs<'a, T, W> {
    pub fn new(value: &'a T) -> Self {
        Self(value, PhantomData)
    }
}
impl<T> SendAs<'_, T, String> {
    pub const TEXT: bool = true;

    pub fn send(self) -> Result<String, PakError>
    where
        T: ToWire<String, true>,
    {
        self.0.to_wire()
    }

    pub fn read<Kind>(value: String) -> Result<T, PakError>
    where
        T: FromWire<String, true, Kind>,
    {
        T::from_wire(value)
    }
}

pub trait Borrowed<W, Kind> {
    fn send(self) -> Result<W, PakError>;
}
impl<'a, T, W, Kind> Borrowed<W, Kind> for SendAs<'a, T, W>
where
    &'a T: TryInto<W, Error: Reason<Kind, Err: Into<Boxed>>>,
{
    fn send(self) -> Result<W, PakError> {
        self.0.try_into().map_err(refused)
    }
}

// The lifetime delays the `Clone` check until the impl is used.
pub trait Cloning<'x> {
    fn cloned(&self) -> Self;
}
impl<T: Clone> Cloning<'_> for T {
    fn cloned(&self) -> Self {
        self.clone()
    }
}

pub trait Cloned<T, W> {
    const TEXT: bool = false;

    fn send<Kind>(&self) -> Result<W, PakError>
    where
        T: ToWire<W, false, Kind>;

    fn read<Kind>(value: W) -> Result<T, PakError>
    where
        T: FromWire<W, false, Kind>,
    {
        T::from_wire(value)
    }
}
impl<T, W> Cloned<T, W> for SendAs<'_, T, W> {
    fn send<Kind>(&self) -> Result<W, PakError>
    where
        T: ToWire<W, false, Kind>,
    {
        self.0.to_wire()
    }
}
