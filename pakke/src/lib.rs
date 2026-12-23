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
#[cfg(feature = "zeroize")]
mod buffer;
#[doc(hidden)]
pub mod convert;
mod decode;
mod encode;
mod error;
#[cfg(feature = "std")]
mod explain;
mod flow;
mod guard;
#[macro_use]
mod impls;
mod old_shape;
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub mod pieces;
#[cfg(feature = "std")]
#[doc(hidden)]
pub mod same_program;
#[cfg(feature = "zeroize")]
mod secret;
mod shape;
mod table;
mod types;

#[cfg(feature = "std")]
pub use assert_shape::{assert_bytes, assert_shape};
pub use decode::decode;
#[doc(hidden)]
pub use decode::decode_derived;
pub use encode::{Message, encode, encode_into};
pub use error::{PakError, PakFailure, PakField, PakReason};
#[cfg(feature = "std")]
pub use explain::{explain, explain_bytes};
#[doc(hidden)]
pub use flow::{Failed, Sink, Source};
#[doc(hidden)]
pub use guard::{Blank, Fallback, Field, Guard, NoBlank, Readable, SentOnly, check_sent};
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub use guard::{
    FieldList, FieldPieces, FieldSecret, Hides, NotZeroize, Open, Wipe, Wiped, check_open,
    check_wiped,
};
#[doc(hidden)]
pub use old_shape::Defaults;
pub use old_shape::{OldShape, PakChanges, decode_from, old_shape};
#[cfg(feature = "macros")]
pub use pakke_macros::Pak;
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub use secret::Secret;
pub use shape::shape;
#[doc(hidden)]
pub use shape::{Parts, Shape, marker};
#[doc(hidden)]
pub use table::{Slots, Walk, write::Block};
pub use types::{Encode, Pak, Reader, Writer};
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub use zeroize::Zeroize;

use decode::read_varint;
use encode::{Buffer, length_of, varint};
use flow::{Entry, Fill, Number};
#[cfg(feature = "zeroize")]
use pieces::Piece;
use table::{Kind, Lane};

/// What the writer counts on, for every message and then for each of its bytes. The reader allows
/// twice that, its `Arc`, its `HashMap` or its 32 bits can take more than what the writer has there.
const FREE_MEMORY: usize = 8 << 20;
const MEMORY_PER_BYTE: usize = 256;
/// For every call into a handwritten type or a conversion. They can take nothing and still need their
/// time, and 16 million of them fit in 4 bytes.
const CALL_MEMORY: usize = 32;

/// Goes after a value that needs more memory than its size allows, and then zeros until it does.
const PADDING: &[u8] = b"pad";

const MAX_DEPTH: usize = 128;
const LEVEL_BYTES: usize = 768;

// Assume every native word could be an 8 byte pointer on the receiver.
#[doc(hidden)]
pub const fn opaque_size<T>() -> usize {
    core::mem::size_of::<T>().saturating_mul(8 / core::mem::size_of::<usize>())
}

/// A pointer has its own alignment, and past 16 we need the one of what it points at.
#[doc(hidden)]
pub const fn alignment<T>(borrows: bool, fields: &[usize]) -> usize {
    let mut align = core::mem::align_of::<T>();
    let mut index = 0;

    while borrows && index < fields.len() {
        if fields[index] > align {
            align = fields[index];
        }
        index += 1;
    }
    align
}

#[doc(hidden)]
pub const fn aggregate_size<T>(borrows: bool, align: usize, variants: &[&[usize]]) -> usize {
    let align = if borrows && align <= 16 { 1 } else { align };
    let max_align = if align > 16 { align } else { 16 };
    let mut largest = if borrows {
        0
    } else {
        core::mem::size_of::<T>()
    };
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

/// An enum or an array can be a table in a table. That's a KB of stack for a type that can be one byte.
#[doc(hidden)]
pub const TABLE_STACK: usize = 96;

// A type that can't hold a list, a Box or a handwritten type is the end of the nesting, however big it is.
// In debug every field needs a few hundred bytes for itself, even a u8.
#[doc(hidden)]
pub const fn stack_size(own: usize, variants: &[&[usize]]) -> usize {
    let mut deepest = 0;
    let mut most = 0;
    let mut variant = 0;

    while variant < variants.len() {
        let fields = variants[variant];
        if fields.len() > most {
            most = fields.len();
        }

        let mut index = 0;
        while index < fields.len() {
            if fields[index] > deepest {
                deepest = fields[index];
            }
            index += 1;
        }
        variant += 1;
    }

    if deepest == 0 {
        return 0;
    }
    own.saturating_add(64)
        .saturating_add(most.saturating_mul(24))
        .saturating_add(deepest)
}

const fn align_size(size: usize, align: usize) -> usize {
    match size.checked_next_multiple_of(align) {
        Some(padded) => padded,
        None => usize::MAX,
    }
}

// A value sits on the stack until everything in it is read, so big ones use up the depth faster.
// Release builds need about 5 times its size and debug builds 10 to 20. With these numbers a
// recursive type of up to 24 KB fits in 512 KiB for release and 2 MiB for debug.
const fn levels<T: Encode>() -> usize {
    let levels = T::STACK / LEVEL_BYTES;
    if levels > MAX_DEPTH / 2 {
        return MAX_DEPTH / 2;
    }

    levels + 1
}

/// For a message in a message. A handwritten type counts its own when it's written or read.
const fn own_levels<T: Encode>() -> usize {
    if T::HANDWRITTEN { 0 } else { levels::<T>() }
}

#[inline]
fn deeper(depth: usize, levels: usize) -> Result<usize, PakError> {
    let depth = depth + levels;
    if depth > MAX_DEPTH {
        return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
    }

    Ok(depth)
}

/// What a `T` in a list or a Box takes. An empty one still has to cost something, or a few bytes could ask for all of them.
const fn slot<T: Encode>() -> usize {
    let size = inline::<T>();
    if size > 8 { size } else { 8 }
}

/// A handwritten type can say it's smaller than it is.
const fn inline<T: Encode>() -> usize {
    let size = size_of::<T>();
    if size > T::INLINE && !T::BORROWS {
        return size;
    }
    T::INLINE
}

fn memory_budget(bytes: usize) -> u64 {
    (bytes as u64)
        .saturating_mul(MEMORY_PER_BYTE as u64)
        .saturating_add(FREE_MEMORY as u64)
        .saturating_mul(2)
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
pub trait MaxLen: sealed::Sealed + Encode {
    const UNIT: &'static str = "values";

    fn max_len_count(&self) -> usize;
}

#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "pakke can't read `{Self}` with a `max_len`",
    note = "it's for text and lists, and a borrowed one can only be sent, so read it into a `String` or a `Vec`"
)]
pub trait GetMax: MaxLen + Pak {
    fn get_max<'a, S: Source<'a>>(source: &mut S, max: usize) -> Result<Self, Failed>;
}

// This is sealed because the derived code relies on `get_max` to enforce `max_len`.
mod sealed {
    pub trait Sealed {}
}

#[doc(hidden)]
#[inline]
pub fn put_max<T: MaxLen, S: Sink>(value: &T, sink: &mut S, max: usize) -> Result<(), PakError> {
    allowed(value.max_len_count(), max, T::UNIT)?;

    value.put_in(sink)
}

/// For a `max_len` on the way out, the reader asks its [`Budget`](types::Budget::within).
#[inline]
fn allowed(count: usize, max: usize, unit: &'static str) -> Result<(), PakError> {
    if count > max && !encode::is_trusted() {
        return Err(over_max_len(count, max, unit));
    }

    Ok(())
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
