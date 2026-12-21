#![deny(unsafe_code)]
#![cfg_attr(not(feature = "std"), no_std)]
#![doc = include_str!("../README.md")]
#![allow(clippy::test_attr_in_doctest)]

extern crate alloc;
extern crate self as pakke;

#[doc = include_str!("../docs/format.md")]
pub mod format {}
#[cfg(feature = "std")]
mod assert_shape;
mod bits;
mod columns;
#[doc(hidden)]
pub mod convert;
mod decode;
mod encode;
#[cfg(feature = "std")]
mod explain;
#[macro_use]
mod fields;
mod fixed;
mod impls;
#[cfg(feature = "jiff")]
mod jiff;
mod shape;
mod types;

#[cfg(feature = "std")]
pub use assert_shape::{assert_bytes, assert_shape};
#[doc(hidden)]
pub use columns::{Layout, Pack, Survey, Unpack};
pub use decode::decode;
#[doc(hidden)]
pub use decode::decode_value;
#[doc(hidden)]
pub use encode::encode_value;
pub use encode::{Encode, encode};
#[cfg(feature = "std")]
pub use explain::{explain, explain_bytes};
#[cfg(feature = "macros")]
pub use pakke_macros::Pak;
#[doc(hidden)]
pub use shape::Shape;
pub use shape::shape;
pub(crate) use types::PakReason;
pub use types::{Pak, PakError, Reader, Writer};

const MAX_DEPTH: usize = 128;
const DEPTH_BYTES: usize = 4096;

// Assume every native word could be an 8 byte pointer on the receiver.
#[doc(hidden)]
pub const fn opaque_size<T>() -> usize {
    core::mem::size_of::<T>().saturating_mul(8 / core::mem::size_of::<usize>())
}

#[doc(hidden)]
pub const fn aggregate_size<T>(variants: &[&[usize]]) -> usize {
    let align = core::mem::align_of::<T>();
    let max_align = if align > 16 { align } else { 16 };
    let mut largest = core::mem::size_of::<T>();
    let mut variant = 0;

    let tag = match variants.len() {
        0 | 1 => 0usize,
        2..=256 => 1,
        257..=65536 => 2,
        _ => 4,
    };
    while variant < variants.len() {
        let fields = variants[variant];
        let mut size = tag;
        let mut alignment = align;
        let mut index = 0;

        while index < fields.len() {
            let field = fields[index];
            if field != 0 {
                let mut padding = 1 << field.trailing_zeros();
                if padding > max_align {
                    padding = max_align;
                }

                size = align_size(size, padding).saturating_add(field);
                if padding > alignment {
                    alignment = padding;
                }
            }
            index += 1;
        }

        size = align_size(size, alignment);
        if size > largest {
            largest = size;
        }
        variant += 1;
    }

    largest
}

const fn align_size(size: usize, align: usize) -> usize {
    match size.checked_next_multiple_of(align) {
        Some(padded) => padded,
        None => usize::MAX,
    }
}

// A value bound for the heap sits on the stack until its fields are read, so big ones use up the depth faster.
fn nest(depth: usize, size: usize) -> Result<usize, PakError> {
    let depth = depth + (size / DEPTH_BYTES).min(MAX_DEPTH / 2);
    if depth > MAX_DEPTH {
        return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
    }

    Ok(depth)
}

fn value_budget(bytes: usize) -> usize {
    bytes.saturating_mul(64).saturating_add(512)
}

fn memory_budget(bytes: usize) -> usize {
    bytes.saturating_mul(256).saturating_add(8 << 20)
}

// Charge the whole input once for strings and fixed width slices. Packed bools
// expand the most, to eight bytes per input byte.
fn wire_memory(bytes: usize) -> usize {
    bytes.saturating_mul(8)
}

#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has to be Copy to sit in a packed struct that derives Pak",
    label = "copied out of the packed struct before it's encoded",
    note = "a packed field can sit off its alignment, so it can't be borrowed in place. make it Copy or remove the packed representation"
)]
pub trait PackedField: Copy {}
impl<T: Copy> PackedField for T {}

#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`max_len` works on `Vec`, `String`, `ArrayVec`, `ArrayString`, paths and slices or strings in `Box`, `Arc`, `Rc` or `Cow`",
    label = "`{Self}` isn't one of them"
)]
pub trait MaxLen: sealed::Sealed + Pak {
    fn decode_max(reader: &mut Reader<'_>, max: usize) -> Result<Self, PakError>;

    fn decode_max_row(
        reader: &mut Reader<'_>,
        _: &mut Unpack<'_>,
        max: usize,
    ) -> Result<Self, PakError> {
        Self::decode_max(reader, max)
    }

    const UNIT: &'static str = "values";

    fn max_len_count(&self) -> usize;
}

// This is sealed because the derived code relies on `decode_max` to enforce `max_len`.
mod sealed {
    pub trait Sealed {}
}

#[doc(hidden)]
#[inline]
pub fn field<T>(
    result: Result<T, PakError>,
    ty: &'static str,
    field: &'static str,
) -> Result<T, PakError> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => Err(error.field(ty, field)),
    }
}

#[doc(hidden)]
#[inline]
pub fn write_max<T: Pak + MaxLen>(
    writer: &mut Writer,
    value: &T,
    max: usize,
) -> Result<(), PakError> {
    within(value.max_len_count(), max, T::UNIT)?;

    writer.write(value)
}

#[doc(hidden)]
#[inline]
pub fn read_max<T: Pak + MaxLen>(reader: &mut Reader<'_>, max: usize) -> Result<T, PakError> {
    reader.read_with(|reader| T::decode_max(reader, max))
}

#[doc(hidden)]
#[inline]
pub fn read_max_field<T: MaxLen, const COLUMNS: bool>(
    reader: &mut Reader<'_>,
    columns: &mut Unpack<'_>,
    max: usize,
) -> Result<T, PakError> {
    if COLUMNS && T::ROW.packed {
        reader.charge(T::MEMORY.saturating_sub(T::INLINE))?;
        return T::decode_max_row(reader, columns, max);
    }

    read_max(reader, max)
}

#[doc(hidden)]
#[inline]
pub fn check_max<T: MaxLen>(value: &T, max: usize) -> Result<(), PakError> {
    within(value.max_len_count(), max, T::UNIT)
}

#[inline]
fn within(count: usize, max: usize, unit: &'static str) -> Result<(), PakError> {
    if count > max {
        return Err(over_max_len(count, max, unit));
    }

    Ok(())
}

#[cold]
fn over_max_len(count: usize, max: usize, unit: &'static str) -> PakError {
    PakReason::MaxLen { count, max, unit }.into()
}

#[doc(hidden)]
#[inline]
pub fn write_packed<T: Pak + PackedField>(writer: &mut Writer, field: T) -> Result<(), PakError> {
    writer.write(&field)
}
