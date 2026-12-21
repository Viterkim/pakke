use super::{Layout, Pack, Shape, Survey, Unpack};
use alloc::{boxed::Box, string::String, vec::Vec};
use core::cell::Cell;
use er::*;

/// Use `#[derive(Pak)]` on the types you send.
///
/// When writing an impl by hand, go through [`Writer::write`] and [`Reader::read`] for nested fields so the depth and memory limits still apply.
/// With `std`, a nested call to [`pakke::decode`](super::decode()) shares the remaining memory budget, but with only `alloc` each call gets its own.
/// To reject a value in `decode_data`, return `Err(PakError::new("invalid tag"))`.
#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}`",
    note = "put `#[derive(Pak)]` on it when it's your own type, or `#[pak(as = String)]` on the field when it's somebody else's",
    note = "a message owns what's in it, so send `String` for `&str` and `Vec<T>` for `&[T]`"
)]
pub trait Pak: Sized {
    /// Inline size counted when a collection or enum holds this type, assuming 8 byte pointers.
    const INLINE: usize = super::opaque_size::<Self>();

    /// Extra memory charged per value beyond its wire bytes. You can set this to 0 if those bytes already cover it.
    const MEMORY: usize = Self::INLINE;

    /// When you change a handwritten format or a type you encode in it, bump this so [`pakke::shape`](super::shape()) changes too.
    const VERSION: usize = 0;

    #[doc(hidden)]
    fn wire_shape(shape: &mut impl Shape) {
        shape.opaque::<Self>();
    }

    #[doc(hidden)]
    fn initial_capacity(&self) -> usize {
        if Self::ROW.list {
            0
        } else {
            Self::INLINE.min(64)
        }
    }

    #[doc(hidden)]
    fn slice_capacity(count: usize) -> usize {
        if super::columns::fits::<Self>(count) || Self::ROW.fixed.is_some() {
            0
        } else {
            24
        }
    }

    #[doc(hidden)]
    const ROW: Layout = Layout::PLAIN;

    #[doc(hidden)]
    fn survey_row(&self, survey: &mut Survey<'_>) {
        survey.hint = survey.hint.saturating_add(size_of::<Self>().min(64));
    }

    #[doc(hidden)]
    fn encode_row<const COLUMNS: bool>(
        &self,
        writer: &mut Writer,
        _columns: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        self.encode_data(writer)
    }

    #[doc(hidden)]
    fn decode_row<const COLUMNS: bool>(
        reader: &mut Reader<'_>,
        _columns: &mut Unpack<'_>,
    ) -> Result<Self, PakError> {
        Self::decode_data(reader)
    }

    #[doc(hidden)]
    #[inline(always)]
    fn encode_fixed(
        values: &[Self],
        writer: &mut Writer,
        pack: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        values
            .iter()
            .try_for_each(|value| value.encode_row::<true>(writer, pack))
    }

    #[doc(hidden)]
    #[inline(always)]
    fn decode_fixed<const N: usize>(
        reader: &mut Reader<'_>,
        unpack: &mut Unpack<'_>,
    ) -> Result<[Self; N], PakError> {
        super::impls::array(|| Self::decode_row::<true>(reader, unpack))
    }

    #[doc(hidden)]
    fn decode_nested<const N: usize, const M: usize>(
        reader: &mut Reader<'_>,
        unpack: &mut Unpack<'_>,
    ) -> Result<[[Self; N]; M], PakError> {
        super::impls::array(|| Self::decode_fixed(reader, unpack))
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError>;

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError>;

    #[doc(hidden)]
    fn encode_slice(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        super::impls::encode_slice(values, writer)
    }

    #[doc(hidden)]
    fn decode_vec(reader: &mut Reader<'_>, max: usize) -> Result<Vec<Self>, PakError> {
        super::impls::decode_vec(reader, max)
    }

    #[doc(hidden)]
    fn encode_array<const N: usize>(
        values: &[Self; N],
        writer: &mut Writer,
    ) -> Result<(), PakError> {
        writer.write_elements(values, |writer, value| value.encode_data(writer))
    }

    #[doc(hidden)]
    fn decode_array<const N: usize>(reader: &mut Reader<'_>) -> Result<[Self; N], PakError> {
        super::impls::decode_array(reader)
    }
}

pub struct Values {
    pub count: usize,
    pub limit: usize,
}

/// Where a handwritten [`Pak::encode_data`] writes its bytes.
pub struct Writer {
    pub(super) plain: bool,
    pub(super) memory: usize,
    pub(super) bytes: Vec<u8>,
    pub(super) depth: usize,
    pub(super) values: Values,
}

pub struct Budget {
    pub left: Cell<usize>,
    pub over: Cell<bool>,
}

/// Where a handwritten [`Pak::decode_data`] reads its bytes from.
pub struct Reader<'a> {
    pub(super) memory_limit: usize,
    pub(super) budget: &'a Budget,
    pub(super) rest: &'a [u8],
    pub(super) total: usize,
    pub(super) depth: usize,
    pub(super) values: Values,
}

/// Why encoding or decoding failed. [`encode`](crate::encode()) and [`decode`](crate::decode()) give you a printed report next to it.
#[derive(Er)]
#[er(no_new)]
pub struct PakError {
    #[er(source)]
    pub(super) reason: Box<PakReason>,
}

#[derive(Er)]
pub(crate) enum PakReason {
    MaxLen {
        count: usize,
        max: usize,
        unit: &'static str,
    },
    TooDeep {
        max: usize,
    },
    TooManyValues {
        max: usize,
    },
    TooMuchMemory {
        max: usize,
    },
    MemoryDuringDecode {
        limit: usize,
        #[er(source)]
        error: Box<PakReason>,
    },
    ExtraBytes(usize),
    IncompleteFixed,
    MissingEndBit,
    CountOverflow,
    Allocation {
        count: usize,
        #[er(source)]
        error: alloc::collections::TryReserveError,
    },
    NonzeroPadding,
    Infallible,
    WrongArrayLength,
    InvalidChar(u64),
    InvalidBool(u8),
    InvalidOptionTag(u8),
    InvalidResultTag(u8),
    InvalidNumber,
    InvalidColumn,
    Truncated,
    Parse {
        ty: &'static str,
        #[er(source)]
        error: Box<dyn core::error::Error + Send + Sync>,
        #[er(fmt_skip)]
        report: Option<String>,
    },
    Conversion {
        from: &'static str,
        to: &'static str,
        #[er(source)]
        error: Box<dyn core::error::Error + Send + Sync>,
        #[er(fmt_skip)]
        report: Option<String>,
    },
    External {
        #[er(source)]
        error: Box<dyn core::error::Error + Send + Sync>,
        #[er(fmt_skip)]
        report: Option<String>,
    },
    Field {
        ty: &'static str,
        field: &'static str,
        #[er(source)]
        error: Box<PakReason>,
    },
    EmptyEnum {
        ty: &'static str,
    },
    Variant {
        ty: &'static str,
        tag: usize,
    },
    Integer(#[er(source)] core::num::TryFromIntError),
    Utf8(#[er(source)] core::str::Utf8Error),
}
