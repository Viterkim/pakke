use super::{PackedField, PakError, PakReason, Reader, Writer, decode::reserve, opaque_size};
use alloc::{
    boxed::Box,
    string::{String, ToString},
    vec::Vec,
};
use core::{any::type_name, error::Error, fmt::Display, marker::PhantomData, str::FromStr};
use er::*;

type Boxed = Box<dyn Error + Send + Sync>;

er_lib_callback! {
    #[diagnostic::on_unimplemented(
        message = "reading it back can fail with `{Self}`, that's not an error",
        note = "wrap it in your own type that fails with an `Error` or a `(YourError, String)`",
        note = "in a generic type a pair needs `#[pak(bound = \"T: Display + FromStr<Err = (YourError, String)>\")]` on the type"
    )]
    trait Reason;
}

pub fn send_vec<T, W>(
    writer: &mut Writer,
    values: &[T],
    mut send: impl FnMut(&mut Writer, &T) -> W,
) -> Vec<W> {
    writer.charge(opaque_size::<T>().saturating_mul(values.len()));
    values.iter().map(|value| send(writer, value)).collect()
}

pub fn read_vec<T, W>(
    reader: &mut Reader<'_>,
    values: Vec<W>,
    mut read: impl FnMut(&mut Reader<'_>, W) -> Result<T, PakError>,
) -> Result<Vec<T>, PakError> {
    reader.charge(size_of::<T>().saturating_mul(values.len()))?;
    let mut result = reserve(values.len())?;

    for value in values {
        result.push(read(reader, value)?);
    }
    Ok(result)
}

pub fn copy<T: PackedField>(value: T) -> T {
    value
}

#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}` as `{W}`",
    note = "for String, implement Display on `{Self}`",
    note = "for other types, implement `Into<{W}>` for `&{Self}` or `Clone + Into<{W}>` for `{Self}`"
)]
pub trait ToWire<W, const TEXT: bool> {
    fn to_wire(&self) -> W;
}
impl<T: Display> ToWire<String, true> for T {
    fn to_wire(&self) -> String {
        self.to_string()
    }
}
impl<T: Clone + Into<W>, W> ToWire<W, false> for T {
    fn to_wire(&self) -> W {
        self.clone().into()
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
        match text.parse::<T>() {
            Ok(value) => Ok(value),
            Err(error) => {
                let (error, report) = error.into_parts();
                let error = error.into();
                let ty = type_name::<T>();
                Err(PakReason::Parse { ty, error, report }.into())
            }
        }
    }
}
impl<T: TryFrom<W, Error: Reason<Kind, Err: Into<Boxed>>>, W, Kind> FromWire<W, false, Kind> for T {
    fn from_wire(value: W) -> Result<Self, PakError> {
        match T::try_from(value) {
            Ok(value) => Ok(value),
            Err(error) => {
                let (error, report) = error.into_parts();
                let error = error.into();
                Err(PakReason::Conversion {
                    from: type_name::<W>(),
                    to: type_name::<T>(),
                    error,
                    report,
                }
                .into())
            }
        }
    }
}

pub struct SendAs<'a, T, W>(&'a T, PhantomData<W>);
impl<'a, T, W> SendAs<'a, T, W> {
    pub fn new(value: &'a T) -> Self {
        Self(value, PhantomData)
    }
}
impl<T> SendAs<'_, T, String> {
    pub const TEXT: bool = true;

    pub fn send(self) -> String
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

pub trait Borrowed<W> {
    fn send(self) -> W;
}
impl<'a, T, W> Borrowed<W> for SendAs<'a, T, W>
where
    &'a T: Into<W>,
{
    fn send(self) -> W {
        self.0.into()
    }
}

pub trait Owned<T, W> {
    const TEXT: bool = false;

    fn send(&self) -> W
    where
        T: ToWire<W, false>;

    fn read<Kind>(value: W) -> Result<T, PakError>
    where
        T: FromWire<W, false, Kind>,
    {
        T::from_wire(value)
    }
}
impl<T, W> Owned<T, W> for SendAs<'_, T, W> {
    fn send(&self) -> W
    where
        T: ToWire<W, false>,
    {
        self.0.to_wire()
    }
}
