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
mod cache;
mod change;
#[doc(hidden)]
pub mod convert;
mod crc;
mod decode;
#[cfg(all(feature = "std", not(target_family = "wasm")))]
mod disk;
mod encode;
mod error;
#[cfg(feature = "std")]
mod explain;
mod file;
mod flow;
mod guard;
mod impls;
mod most;
mod old_shape;
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub mod pieces;
#[cfg(feature = "std")]
#[doc(hidden)]
pub mod same_program;
#[cfg(feature = "zeroize")]
mod secret;
#[cfg(feature = "zeroize")]
mod secret_bytes;
mod sent;
mod shape;
mod table;
mod types;

#[cfg(feature = "std")]
pub use assert_shape::{assert_bytes, assert_shape};
pub use change::{PakChange, PakChangeKind, PakPath, PakStep};
pub use decode::decode;
#[doc(hidden)]
pub use decode::decode_derived;
#[cfg(all(feature = "std", not(target_family = "wasm")))]
pub use disk::{load_file, save_file};
pub use encode::{Message, encode, encode_into, encoded_len};
pub use error::{PakError, PakFailure, PakField, PakReason};
#[cfg(feature = "std")]
pub use explain::{explain, explain_bytes};
pub use file::{load, save, save_cache};
#[doc(hidden)]
pub use flow::{Failed, Sink, Source, get_max, put_max};
#[doc(hidden)]
pub use guard::{
    Blank, Fallback, Field, Guard, NoBlank, ReadIf, Readable, SentOnly, check_field, check_read,
    check_sent,
};
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub use guard::{
    Dropped, FieldList, FieldPieces, FieldSecret, Hides, KeepsBytes, NotZeroize, Open, Wipe, Wiped,
    check_open, check_secret_declared, check_wiped, has_marks,
};
pub use most::max_len;
#[doc(hidden)]
pub use most::{Held, Most};
#[doc(hidden)]
pub use old_shape::Defaults;
#[cfg(feature = "zeroize")]
pub use old_shape::PakAnySecret;
#[cfg(feature = "std")]
pub use old_shape::compare_shape;
pub use old_shape::{OldShape, PakAnyType, old_shape};
#[cfg(feature = "macros")]
pub use pakke_macros::Pak;
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub use secret::{Secret, redact};
#[cfg(feature = "zeroize")]
pub use secret_bytes::PakSecretBytes;
pub use sent::SentBytes;
#[cfg(feature = "zeroize")]
#[doc(hidden)]
pub use sent::check_sent_as;
#[doc(hidden)]
pub use sent::{PlainBytes, check_unmarked};
#[doc(hidden)]
pub use shape::{Parts, Shape, marker};
pub use shape::{shape, shape_names};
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

// Decode allows twice as much memory because an `Arc` or `HashMap` can cost more on the receiving end.
const FREE_MEMORY: usize = 8 << 20;
const MEMORY_PER_BYTE: usize = 256;
// Four bytes can ask for 16 million calls on empty values.
const CALL_MEMORY: usize = 32;

const PADDING: &[u8] = b"pad";

const WHOLE: &str = "bytes in the message";
const ITEMS: &str = "items in the message";

const MAX_DEPTH: usize = 128;
const LEVEL_BYTES: usize = 768;

// Assume every native word could be an 8 byte pointer on the receiver.
#[doc(hidden)]
pub const fn opaque_size<T>() -> usize {
    core::mem::size_of::<T>().saturating_mul(8 / core::mem::size_of::<usize>())
}

#[doc(hidden)]
pub const fn alignment<T: Encode>(fields: &[usize]) -> usize {
    let mut align = core::mem::align_of::<T>();
    let mut index = 0;

    while T::BORROWS && index < fields.len() {
        if fields[index] > align {
            align = fields[index];
        }
        index += 1;
    }
    align
}

#[doc(hidden)]
pub const fn struct_size<T: Encode>(fields: &[usize]) -> usize {
    aggregate_size::<T>(0, &[fields])
}

#[doc(hidden)]
pub const fn aggregate_size<T: Encode>(count: usize, variants: &[&[usize]]) -> usize {
    let align = if T::BORROWS && T::ALIGN <= 16 {
        1
    } else {
        T::ALIGN
    };
    let max_align = if align > 16 { align } else { 16 };
    let tag = match count {
        0 => 0usize,
        1..=256 => 1,
        257..=65536 => 2,
        _ => 4,
    };
    let mut largest = align_size(tag, align);
    if !T::BORROWS && size_of::<T>() > largest {
        largest = size_of::<T>();
    }

    let mut variant = 0;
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

#[doc(hidden)]
pub const TABLE_STACK: usize = 96;

#[doc(hidden)]
pub const fn stack_size(own: usize, fields: &[usize]) -> usize {
    variant_stack(own, fields.len(), fields)
}

#[doc(hidden)]
pub const fn variant_stack(own: usize, width: usize, fields: &[usize]) -> usize {
    let mut deepest = 0;
    let mut index = 0;

    while index < fields.len() {
        if fields[index] > deepest {
            deepest = fields[index];
        }
        index += 1;
    }

    if deepest == 0 {
        return 0;
    }
    own.saturating_add(64)
        .saturating_add(width.saturating_mul(24))
        .saturating_add(deepest)
}

const fn align_size(size: usize, align: usize) -> usize {
    match size.checked_next_multiple_of(align) {
        Some(padded) => padded,
        None => usize::MAX,
    }
}

// Allow for 24 KB recursive values on a 512 KiB release stack or a 2 MiB debug stack.
const fn levels<T: Encode>() -> usize {
    let levels = T::STACK / LEVEL_BYTES;
    if levels > MAX_DEPTH / 2 {
        return MAX_DEPTH / 2;
    }

    levels + 1
}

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

const fn slot<T: Encode>() -> usize {
    let size = inline::<T>();
    if size > 8 { size } else { 8 }
}

// A handwritten `INLINE` can underestimate the size of the type.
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
    message = "`max_len` works on `Vec`, `String`, `ArrayVec`, `ArrayString`, `Zeroizing`, paths, slices or strings in `Box`, `Arc`, `Rc` or `Cow`, and an `Option` of those",
    label = "`{Self}` isn't one of them"
)]
pub trait MaxLen: sealed::Sealed + Encode {
    const HELD: Held;
}

// A handwritten `MaxLen` impl could skip the length check.
mod sealed {
    pub trait Sealed {}
}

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
