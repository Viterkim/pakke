use super::{CALL_MEMORY, Encode, Failed, Fill, Guard, Pak, PakError, Sink, Source, opaque_size};
use alloc::{boxed::Box, string::String, vec::Vec};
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
        note = "wrap it in your own type that fails with an `Error` or a `(YourError, String)`",
        note = "in a generic type a pair needs `#[pak(bound = \"T: Display + FromStr<Err = (YourError, String)>\")]` on the type"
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
    // `pop` leaves the bytes of a value behind, and a field in it can be secret when the list isn't.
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

pub fn charge<'a, T, W: Pak, S: Source<'a>>(source: &S, value: W) -> Result<W, PakError> {
    let mut value = value;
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
    note = "for other types, implement `Into<{W}>` for `&{Self}` or `Clone + Into<{W}>` for `{Self}`, with `#[pak(remote = ..)]` on a copy of the type pakke does that",
    note = "in a generic type the one for `&{Self}` needs a `#[pak(bound = \"...\")]` on the type. That's `T: Pak + Clone` when your `From` for a `&Thing<T>` asks for a `T: Clone`, and `for<'a> &'a T: Into<{W}>, T: From<{W}>` when the field is the `T`"
)]
pub trait ToWire<W, const TEXT: bool, Kind = ()> {
    fn to_wire(&self) -> Result<W, PakError>;
}
impl<T: Display> ToWire<String, true> for T {
    fn to_wire(&self) -> Result<String, PakError> {
        #[cfg(not(feature = "zeroize"))]
        let mut text = String::new();
        // This could be a secret, and a String leaves a copy behind every time it grows.
        #[cfg(feature = "zeroize")]
        let mut text = super::buffer::Text::default();

        if write!(text, "{self}").is_err() {
            return Err(PakError::new("its Display failed"));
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
    value: T,
    checked: Result<(), PakError>,
) -> Result<T, Failed> {
    let mut value = value;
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

/// rustc checks a plain `T: Clone` bound right away, this one only when somebody uses it.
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
