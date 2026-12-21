use super::types::{PakReason, Values};
use super::{
    Layout, MaxLen, Pack, Pak, PakError, Reader, Shape, Survey, Unpack, Writer, bits, columns,
    decode::reserve, fixed, sealed::Sealed,
};
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc;
use alloc::{
    borrow::Cow,
    boxed::Box,
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::Rc,
    string::String,
    vec::Vec,
};
#[cfg(feature = "arrayvec")]
use arrayvec::ArrayString;
use arrayvec::ArrayVec;
use core::any::type_name;
#[cfg(feature = "std")]
use core::hash::{BuildHasher, Hash};
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use er::*;
#[cfg(feature = "std")]
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};
#[cfg(feature = "uuid")]
use uuid::Uuid;

impl Default for Values {
    fn default() -> Self {
        Self {
            count: 0,
            limit: super::value_budget(0),
        }
    }
}

impl Values {
    #[inline]
    pub fn enter(&mut self, bytes: usize) -> Result<(), PakError> {
        // The limit can only go up as we read, so there's no need to recalculate it until we hit it.
        if self.count >= self.limit {
            return self.extend(bytes);
        }

        self.count += 1;
        Ok(())
    }

    #[cold]
    fn extend(&mut self, bytes: usize) -> Result<(), PakError> {
        self.limit = super::value_budget(bytes);
        self.count = self.count.checked_add(1).ok_or(PakReason::CountOverflow)?;

        if self.count > self.limit {
            return Err(PakReason::TooManyValues { max: self.limit }.into());
        }

        Ok(())
    }
}

// Bump this when a value gets different bytes than in the last release. A handwritten
// impl hides the lists inside it, so its shape stays the same when their layout changes.
pub const FORMAT: usize = 1;

#[derive(Er)]
struct CodecErr {
    operation: &'static str,
    ty: &'static str,
    #[er(source)]
    reason: Box<PakReason>,
}

impl PakError {
    /// Wraps your own error, to reject a value in a handwritten [`Pak::decode_data`].
    #[cold]
    pub fn new(error: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> Self {
        match error.into().downcast::<Self>() {
            Ok(error) => *error,
            Err(error) => PakReason::External {
                error,
                report: None,
            }
            .into(),
        }
    }

    #[cold]
    pub(super) fn field(self, ty: &'static str, field: &'static str) -> Self {
        PakReason::Field {
            ty,
            field,
            error: self.reason,
        }
        .into()
    }

    #[doc(hidden)]
    #[cold]
    pub fn empty_enum<T>() -> Self {
        PakReason::EmptyEnum {
            ty: type_name::<T>(),
        }
        .into()
    }

    #[doc(hidden)]
    #[cold]
    pub fn variant<T>(tag: usize) -> Self {
        PakReason::Variant {
            ty: type_name::<T>(),
            tag,
        }
        .into()
    }

    pub(super) fn over_budget(&self) -> bool {
        let mut reason = self.reason.as_ref();
        while let PakReason::Field { error, .. } = reason {
            reason = error;
        }
        matches!(
            reason,
            PakReason::TooMuchMemory { max: _ } | PakReason::TooManyValues { max: _ }
        )
    }

    #[doc(hidden)]
    pub fn into_parts(mut self) -> (Self, String) {
        let mut reports = Vec::new();
        let mut reason = self.reason.as_mut();

        loop {
            let (error, report) = match reason {
                PakReason::Field { error, .. } | PakReason::MemoryDuringDecode { error, .. } => {
                    reason = error;
                    continue;
                }
                PakReason::Parse { error, report, .. }
                | PakReason::Conversion { error, report, .. }
                | PakReason::External { error, report } => (error, report),
                _ => break,
            };

            reports.extend(report.take().filter(|report| !report.is_empty()));

            let Some(nested) = error.downcast_mut::<Self>() else {
                break;
            };
            reason = &mut nested.reason;
        }

        (self, reports.join("\n"))
    }

    #[track_caller]
    pub(super) fn reported<T: ?Sized>(self, operation: &'static str) -> (Self, String) {
        let (error, report) = self.into_parts();
        let failure = CodecErr::new(operation, type_name::<T>(), error.reason);

        let (CodecErr { reason, .. }, report) = failure
            .er_save("codec", (!report.is_empty()).then_some(report))
            .er_split();

        (Self { reason }, report)
    }
}

impl<E: core::error::Error + Send + Sync + 'static> From<(E, String)> for PakError {
    fn from((error, report): (E, String)) -> Self {
        PakReason::External {
            error: Box::new(error),
            report: Some(report),
        }
        .into()
    }
}
impl From<core::num::TryFromIntError> for PakError {
    fn from(error: core::num::TryFromIntError) -> Self {
        Self {
            reason: Box::new(PakReason::Integer(error)),
        }
    }
}
impl From<core::convert::Infallible> for PakError {
    fn from(error: core::convert::Infallible) -> Self {
        match error {}
    }
}
impl From<core::str::Utf8Error> for PakError {
    #[cold]
    fn from(error: core::str::Utf8Error) -> Self {
        Self {
            reason: Box::new(PakReason::Utf8(error)),
        }
    }
}

impl From<PakReason> for PakError {
    #[cold]
    fn from(reason: PakReason) -> Self {
        Self {
            reason: Box::new(reason),
        }
    }
}

macro_rules! leaf {
    ($($args:tt)*) => {
        fn wire_shape(shape: &mut impl Shape) {
            shape.leaf(format_args!($($args)*));
        }
    };
}

macro_rules! nonzero {
    ($($ty:ty),*) => { $(
        impl Pak for core::num::NonZero<$ty> {
            leaf!("NonZero<{}>", stringify!($ty));

            const INLINE: usize = <$ty>::INLINE;
            const MEMORY: usize = <$ty>::MEMORY;
            const ROW: Layout = Layout {
                byte: false,
                ..<$ty>::ROW
            };

            fn survey_row(&self, survey: &mut Survey<'_>) {
                self.get().survey_row(survey);
            }

            fn encode_row<const COLUMNS: bool>(
                &self, writer: &mut Writer, pack: &mut Pack<'_>,
            ) -> Result<(), PakError> {
                self.get().encode_row::<COLUMNS>(writer, pack)
            }

            fn decode_row<const COLUMNS: bool>(
                reader: &mut Reader<'_>, unpack: &mut Unpack<'_>,
            ) -> Result<Self, PakError> {
                let value = <$ty>::decode_row::<COLUMNS>(reader, unpack)?;
                Ok(Self::try_from(value)?)
            }

            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                self.get().encode_data(writer)
            }

            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Ok(Self::try_from(<$ty>::decode_data(reader)?)?)
            }
        }
    )* };
}
nonzero!(
    u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
);

impl Pak for core::convert::Infallible {
    leaf!("Infallible");

    fn encode_data(&self, _: &mut Writer) -> Result<(), PakError> {
        match *self {}
    }

    fn decode_data(_: &mut Reader<'_>) -> Result<Self, PakError> {
        Err(PakError::from(super::PakReason::Infallible))
    }
}

pub fn encode_slice<T: Pak>(values: &[T], writer: &mut Writer) -> Result<(), PakError> {
    if let Some(row) = T::ROW.fixed
        && row.fits(
            writer.depth,
            writer.values.count,
            writer.position(),
            values.len(),
        )
    {
        return row.encode(values, writer);
    }

    if columns::fits::<T>(values.len()) {
        return columns::encode(values, writer);
    }

    writer.length(values.len());
    writer.write_elements(values, |writer, value| {
        writer.nest::<T>(|writer| value.encode_data(writer))
    })
}

pub fn decode_vec<T: Pak>(reader: &mut Reader<'_>, max: usize) -> Result<Vec<T>, PakError> {
    let count = reader.length()?;
    super::within(count, max, "values")?;

    if let Some(row) = T::ROW.fixed
        && row.fits(reader.depth, reader.values.count, reader.position(), count)
        && count <= reader.rest.len() / row.bytes
    {
        return row.decode(reader, count);
    }

    if columns::fits::<T>(count) {
        return columns::decode(reader, count);
    }

    reader.read_elements(count, |reader| {
        if const { size_of::<T>() < super::DEPTH_BYTES } {
            return T::decode_data(reader);
        }

        reader.nest::<T, _>(T::decode_data)
    })
}

pub fn decode_array<T: Pak, const N: usize>(reader: &mut Reader<'_>) -> Result<[T; N], PakError> {
    reader.check_elements::<T>(N)?;
    reader.depth += 1;
    let values = array(|| {
        reader.values.enter(reader.position())?;
        T::decode_data(reader)
    });

    reader.depth -= 1;
    values
}

#[inline(always)]
pub fn array<T, const N: usize>(
    mut next: impl FnMut() -> Result<T, PakError>,
) -> Result<[T; N], PakError> {
    if const { N <= 256 && size_of::<[T; N]>() <= 1024 } {
        let mut values = ArrayVec::<T, N>::new();
        for _ in 0..N {
            values.push(next()?);
        }

        return match values.into_inner() {
            Ok(array) => Ok(array),
            Err(_) => Err(PakReason::WrongArrayLength.into()),
        };
    }

    let mut values = reserve(N)?;
    for _ in 0..N {
        values.push(next()?);
    }

    match values.try_into() {
        Ok(array) => Ok(array),
        Err(_) => Err(PakReason::WrongArrayLength.into()),
    }
}

pub(super) fn copy_array<T: Pak + Copy + Default, const N: usize>(
    reader: &mut Reader<'_>,
) -> Result<[T; N], PakError> {
    let mut values = [T::default(); N];

    for value in &mut values {
        *value = reader.read()?;
    }

    Ok(values)
}

impl Pak for () {
    leaf!("()");

    const INLINE: usize = core::mem::size_of::<Self>();
    const MEMORY: usize = 0;

    fn encode_data(&self, _: &mut Writer) -> Result<(), PakError> {
        Ok(())
    }

    fn decode_data(_: &mut Reader<'_>) -> Result<Self, PakError> {
        Ok(())
    }

    fn decode_array<const N: usize>(reader: &mut Reader<'_>) -> Result<[Self; N], PakError> {
        copy_array(reader)
    }
}

macro_rules! integer_column {
    ($wide:ty, $size:expr) => {
        integer_column!($wide, $size, |value| Ok(Self::try_from(value as $wide)?));
    };
    ($wide:ty, $size:expr, |$value:ident| $convert:expr) => {
        const ROW: Layout = Layout {
            byte: $size == 1,
            ..Layout::NUMBER
        };

        #[inline]
        fn survey_row(&self, survey: &mut Survey<'_>) {
            let value = *self as u64;
            let bytes = if $size == 1 {
                1
            } else if <$wide>::MIN == 0 {
                columns::length(value)
            } else {
                columns::length(columns::difference(value, 0))
            };

            survey.number(value, bytes);
        }

        #[inline(always)]
        fn encode_row<const COLUMNS: bool>(
            &self,
            writer: &mut Writer,
            pack: &mut Pack<'_>,
        ) -> Result<(), PakError> {
            if !pack.number(writer, *self as u64) {
                self.encode_data(writer)?;
            }

            Ok(())
        }

        #[inline(always)]
        fn decode_row<const COLUMNS: bool>(
            reader: &mut Reader<'_>,
            unpack: &mut Unpack<'_>,
        ) -> Result<Self, PakError> {
            match unpack.number()? {
                Some($value) => $convert,
                None => Self::decode_data(reader),
            }
        }
    };
}

macro_rules! integer_array {
    () => {
        fn encode_array<const N: usize>(
            values: &[Self; N],
            writer: &mut Writer,
        ) -> Result<(), PakError> {
            if writer.depth >= super::MAX_DEPTH
                || N > super::value_budget(writer.position()).saturating_sub(writer.values.count)
            {
                return writer.write_elements(values, |writer, value| value.encode_data(writer));
            }

            writer.charge(Self::INLINE.saturating_mul(N));
            writer.values.count += N;
            values
                .iter()
                .try_for_each(|value| value.encode_data(writer))
        }

        fn decode_array<const N: usize>(reader: &mut Reader<'_>) -> Result<[Self; N], PakError> {
            if reader.depth >= super::MAX_DEPTH
                || N > super::value_budget(reader.position()).saturating_sub(reader.values.count)
            {
                return copy_array(reader);
            }

            let mut values = [Self::default(); N];
            for value in &mut values {
                reader.values.count += 1;
                *value = Self::decode_data(reader)?;
            }

            Ok(values)
        }
    };
}

macro_rules! unsigned {
    ($($ty:ty => $size:expr),* $(,)?) => { $(
        impl Pak for $ty {
            leaf!("{}", stringify!($ty));

            const INLINE: usize = $size;
            const MEMORY: usize = 0;
            integer_column!(u64, $size);

            #[inline]
            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                writer.unsigned(*self as u64);
                Ok(())
            }

            #[inline]
            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Ok(Self::try_from(reader.unsigned()?)?)
            }

            integer_array!();
        }
    )* };
}
unsigned!(u16 => 2, u32 => 4, u64 => 8, usize => 8);

macro_rules! signed {
    ($($ty:ty => $size:expr),* $(,)?) => { $(
        impl Pak for $ty {
            leaf!("{}", stringify!($ty));

            const INLINE: usize = $size;
            const MEMORY: usize = 0;
            integer_column!(i64, $size);

            #[inline]
            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                writer.signed(*self as i64);
                Ok(())
            }

            #[inline]
            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Ok(Self::try_from(reader.signed()?)?)
            }

            integer_array!();
        }
    )* };
}
signed!(i16 => 2, i32 => 4, i64 => 8, isize => 8);

impl Pak for u128 {
    leaf!("u128");

    const INLINE: usize = core::mem::size_of::<Self>();
    const MEMORY: usize = 0;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.unsigned_wide(*self);
        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        reader.unsigned_wide()
    }

    integer_array!();
}

impl Pak for i128 {
    leaf!("i128");

    const INLINE: usize = core::mem::size_of::<Self>();
    const MEMORY: usize = 0;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.signed_wide(*self);
        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        reader.signed_wide()
    }

    integer_array!();
}

fn character(value: u64) -> Result<char, PakError> {
    if let Ok(code) = u32::try_from(value)
        && let Some(ch) = char::from_u32(code)
    {
        return Ok(ch);
    }

    Err(PakReason::InvalidChar(value).into())
}

impl Pak for char {
    leaf!("char");

    integer_column!(u64, 4, |value| character(value));

    const INLINE: usize = core::mem::size_of::<Self>();
    const MEMORY: usize = 0;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.unsigned(u64::from(*self));
        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        character(reader.unsigned()?)
    }

    integer_array!();
}

impl Pak for bool {
    leaf!("bool");

    #[inline]
    fn slice_capacity(count: usize) -> usize {
        let size = if count == 0 { 0 } else { count / 8 + 1 };
        size + columns::length(size as u64)
    }

    const ROW: Layout = Layout::BITS;

    #[inline]
    fn survey_row(&self, survey: &mut Survey<'_>) {
        survey.bits(1);
    }

    #[inline]
    fn encode_row<const COLUMNS: bool>(
        &self,
        writer: &mut Writer,
        pack: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        pack.bits(writer, u64::from(*self), 1);
        Ok(())
    }

    #[inline]
    fn decode_row<const COLUMNS: bool>(
        _: &mut Reader<'_>,
        unpack: &mut Unpack<'_>,
    ) -> Result<Self, PakError> {
        Ok(unpack.bits(1)? != 0)
    }

    const INLINE: usize = core::mem::size_of::<Self>();
    const MEMORY: usize = 0;

    #[inline]
    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.bytes.push(u8::from(*self));
        Ok(())
    }

    #[inline]
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        match reader.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            byte => Err(PakReason::InvalidBool(byte).into()),
        }
    }

    fn encode_slice(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        bits::encode_slice(values, writer);
        Ok(())
    }

    fn decode_vec(reader: &mut Reader<'_>, max: usize) -> Result<Vec<Self>, PakError> {
        bits::decode_vec(reader, max)
    }

    fn encode_array<const N: usize>(
        values: &[Self; N],
        writer: &mut Writer,
    ) -> Result<(), PakError> {
        bits::encode_array(values, writer);
        Ok(())
    }

    fn decode_array<const N: usize>(reader: &mut Reader<'_>) -> Result<[Self; N], PakError> {
        bits::decode_array(reader)
    }
}

macro_rules! fixed_array {
    () => {
        #[inline(always)]
        fn encode_fixed(
            values: &[Self],
            _: &mut Writer,
            pack: &mut Pack<'_>,
        ) -> Result<(), PakError> {
            fixed::pack(values, pack, Self::to_le_bytes);
            Ok(())
        }

        #[inline(always)]
        fn decode_fixed<const N: usize>(
            _: &mut Reader<'_>,
            unpack: &mut Unpack<'_>,
        ) -> Result<[Self; N], PakError> {
            let [values] = fixed::unpack(unpack, Self::from_le_bytes)?;
            Ok(values)
        }

        #[inline(always)]
        fn decode_nested<const N: usize, const M: usize>(
            _: &mut Reader<'_>,
            unpack: &mut Unpack<'_>,
        ) -> Result<[[Self; N]; M], PakError> {
            fixed::unpack(unpack, Self::from_le_bytes)
        }
    };
}

impl Pak for u8 {
    leaf!("u8");

    #[inline]
    fn slice_capacity(count: usize) -> usize {
        count + columns::length(count as u64)
    }

    integer_column!(u64, 1);
    fixed_array!();

    const INLINE: usize = core::mem::size_of::<Self>();
    const MEMORY: usize = 0;

    #[inline]
    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.bytes.push(*self);
        Ok(())
    }

    #[inline]
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        reader.byte()
    }

    fn encode_slice(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        writer.slice(values);
        Ok(())
    }

    fn decode_vec(reader: &mut Reader<'_>, max: usize) -> Result<Vec<Self>, PakError> {
        let bytes = reader.slice()?;
        super::within(bytes.len(), max, "values")?;

        Ok(bytes.to_vec())
    }

    fn encode_array<const N: usize>(
        values: &[Self; N],
        writer: &mut Writer,
    ) -> Result<(), PakError> {
        writer.bytes.extend_from_slice(values);
        Ok(())
    }

    fn decode_array<const N: usize>(reader: &mut Reader<'_>) -> Result<[Self; N], PakError> {
        reader.array()
    }
}

impl Pak for i8 {
    leaf!("i8");

    #[inline]
    fn slice_capacity(count: usize) -> usize {
        count + columns::length(count as u64)
    }

    integer_column!(i64, 1);
    fixed_array!();

    const INLINE: usize = core::mem::size_of::<Self>();
    const MEMORY: usize = 0;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.bytes.push(*self as u8);
        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Ok(reader.byte()? as i8)
    }

    fn encode_slice(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        fixed::encode_slice(values, writer, |value| value.to_le_bytes());
        Ok(())
    }

    fn decode_vec(reader: &mut Reader<'_>, max: usize) -> Result<Vec<Self>, PakError> {
        let bytes = reader.slice()?;
        super::within(bytes.len(), max, "values")?;

        Ok(bytemuck::cast_slice(bytes).to_vec())
    }

    fn encode_array<const N: usize>(
        values: &[Self; N],
        writer: &mut Writer,
    ) -> Result<(), PakError> {
        writer.bytes.extend(values.iter().map(|&value| value as u8));
        Ok(())
    }

    fn decode_array<const N: usize>(reader: &mut Reader<'_>) -> Result<[Self; N], PakError> {
        Ok(reader.array::<N>()?.map(|byte| byte as i8))
    }
}

macro_rules! float {
    ($($ty:ty),* $(,)?) => { $(
        impl Pak for $ty {
            leaf!("{}", stringify!($ty));

            #[inline]
            fn slice_capacity(count: usize) -> usize {
                let size = count * size_of::<Self>();
                size + columns::length(size as u64)
            }

            const INLINE: usize = core::mem::size_of::<Self>();
            const MEMORY: usize = 0;

            const ROW: Layout = Layout {
                fixed: Some(fixed::Row::float(size_of::<Self>())),
                ..Layout::PLAIN
            };

            fixed_array!();

            #[inline]
            fn survey_row(&self, survey: &mut Survey<'_>) {
                survey.bytes(size_of::<Self>());
            }

            #[inline]
            fn encode_row<const COLUMNS: bool>(
                &self, _: &mut Writer, pack: &mut Pack<'_>,
            ) -> Result<(), PakError> {
                let end = pack.index + size_of::<Self>();
                pack.fixed[pack.index..end].copy_from_slice(&self.to_le_bytes());
                pack.index = end;
                Ok(())
            }

            #[inline]
            fn decode_row<const COLUMNS: bool>(
                _: &mut Reader<'_>, unpack: &mut Unpack<'_>,
            ) -> Result<Self, PakError> {
                let Some((bytes, rest)) = unpack.fixed.split_first_chunk() else {
                    return Err(PakReason::Truncated.into());
                };

                unpack.fixed = rest;
                Ok(Self::from_le_bytes(*bytes))
            }

            #[inline]
            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                writer.bytes.extend_from_slice(&self.to_le_bytes());
                Ok(())
            }

            #[inline]
            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Ok(Self::from_le_bytes(reader.array()?))
            }

            fn encode_slice(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
                fixed::encode_slice(values, writer, |value| value.to_le_bytes());
                Ok(())
            }

            fn decode_vec(reader: &mut Reader<'_>, max: usize) -> Result<Vec<Self>, PakError> {
                fixed::decode_vec(reader, max, Self::from_le_bytes)
            }

            fn encode_array<const N: usize>(values: &[Self; N], writer: &mut Writer) -> Result<(), PakError> {
                fixed::encode_array(values, writer)
            }

            fn decode_array<const N: usize>(reader: &mut Reader<'_>) -> Result<[Self; N], PakError> {
                fixed::decode_array(reader)
            }
        }
    )* };
}
float!(f32, f64);

macro_rules! ip_address {
    ($ty:ty, $len:literal) => {
        impl Pak for $ty {
            leaf!("{}", stringify!($ty));

            const INLINE: usize = $len;
            const MEMORY: usize = 0;

            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                writer.bytes.extend_from_slice(&self.octets());
                Ok(())
            }

            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Ok(Self::from(reader.array::<$len>()?))
            }
        }
    };
}
ip_address!(Ipv4Addr, 4);
ip_address!(Ipv6Addr, 16);

impl Pak for IpAddr {
    leaf!("IpAddr");

    const INLINE: usize = size_of::<Self>();
    const MEMORY: usize = 0;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        match self {
            Self::V4(ip) => {
                writer.bytes.push(0);
                ip.encode_data(writer)
            }
            Self::V6(ip) => {
                writer.bytes.push(1);
                ip.encode_data(writer)
            }
        }
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        match reader.byte()? {
            0 => Ipv4Addr::decode_data(reader).map(Self::V4),
            1 => Ipv6Addr::decode_data(reader).map(Self::V6),
            tag => Err(PakError::variant::<Self>(tag.into())),
        }
    }
}

#[cfg(feature = "uuid")]
impl Pak for Uuid {
    leaf!("Uuid");

    const INLINE: usize = 16;
    const MEMORY: usize = 0;

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.bytes.extend_from_slice(self.as_bytes());
        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Ok(Self::from_bytes(reader.array()?))
    }
}

macro_rules! text {
    (@len $value:ident) => {
        $value.len()
    };
    (@len $value:ident, path) => {
        $value.as_os_str().len()
    };
    (@bytes $value:ident) => {
        $value.as_bytes()
    };
    (@bytes $value:ident, path) => {
        $value
            .to_str()
            .ok_or_else(|| PakError::new("path isn't valid UTF8"))?
            .as_bytes()
    };
    ($ty:ty, $label:expr, $inline:expr, $memory:expr, $(const $n:ident,)? |$text:ident| $convert:expr $(, $kind:ident)?) => {
        impl $(<const $n: usize>)? Pak for $ty {
            leaf!($label $(, $n)?);

            const INLINE: usize = $inline;
            const MEMORY: usize = $memory;
            const ROW: Layout = Layout {
                text: true,
                ..Layout::NUMBER
            };

            #[inline]
            fn initial_capacity(&self) -> usize {
                let len = self.max_len_count();
                len + columns::length(len as u64)
            }

            #[inline]
            fn survey_row(&self, survey: &mut Survey<'_>) {
                let len = self.max_len_count();
                survey.bytes(len);
                len.survey_row(survey);
            }

            #[inline(always)]
            fn encode_row<const COLUMNS: bool>(
                &self,
                writer: &mut Writer,
                pack: &mut Pack<'_>,
            ) -> Result<(), PakError> {
                let bytes = text!(@bytes self $(, $kind)?);
                bytes.len().encode_row::<true>(writer, pack)?;
                writer.bytes.extend_from_slice(bytes);
                Ok(())
            }

            #[inline]
            fn decode_row<const COLUMNS: bool>(
                reader: &mut Reader<'_>,
                unpack: &mut Unpack<'_>,
            ) -> Result<Self, PakError> {
                Self::decode_max_row(reader, unpack, usize::MAX)
            }

            #[inline]
            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                writer.slice(text!(@bytes self $(, $kind)?));
                Ok(())
            }

            #[inline(always)]
            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Self::decode_max(reader, usize::MAX)
            }
        }
        impl $(<const $n: usize>)? Sealed for $ty {}
        impl $(<const $n: usize>)? MaxLen for $ty {
            const UNIT: &'static str = "bytes";

            #[inline]
            fn decode_max_row(
                reader: &mut Reader<'_>,
                unpack: &mut Unpack<'_>,
                max: usize,
            ) -> Result<Self, PakError> {
                let length = usize::decode_row::<true>(reader, unpack)?;
                super::within(length, max$(.min($n))?, "bytes")?;

                let $text = unpack.text(reader.take(length)?)?;
                $convert
            }

            #[inline(always)]
            fn decode_max(reader: &mut Reader<'_>, max: usize) -> Result<Self, PakError> {
                let bytes = reader.slice()?;
                super::within(bytes.len(), max$(.min($n))?, "bytes")?;

                let $text = core::str::from_utf8(bytes)?;
                $convert
            }

            #[inline]
            fn max_len_count(&self) -> usize {
                text!(@len self $(, $kind)?)
            }
        }
    };
}
text!(String, "String", 24, 0, |text| Ok(text.into()));
text!(Box<str>, "Box<str>", 16, 0, |text| Ok(text.into()));
text!(Cow<'_, str>, "Cow<str>", 24, 0, |text| Ok(Cow::Owned(
    text.into()
)));
#[cfg(feature = "std")]
text!(PathBuf, "PathBuf", 24, 0, |text| Ok(text.into()), path);
#[cfg(feature = "std")]
text!(
    Box<Path>,
    "Box<Path>",
    16,
    0,
    |text| Ok(Path::new(text).into()),
    path
);
#[cfg(feature = "arrayvec")]
text!(ArrayString<N>, "ArrayString<{}>", size_of::<Self>(), Self::INLINE, const N, |text| match Self::from(text) {
    Ok(value) => Ok(value),
    Err(_) => Err(PakReason::WrongArrayLength.into()),
});

// A handwritten decode_vec can ignore max, and the derived max_len counts on this check.
fn decode_max_vec<T: Pak>(reader: &mut Reader<'_>, max: usize) -> Result<Vec<T>, PakError> {
    let values = T::decode_vec(reader, max)?;

    super::within(values.len(), max, "values")?;
    Ok(values)
}

impl<T> Sealed for Vec<T> {}
impl<T> Sealed for Box<[T]> {}
impl<T: Clone> Sealed for Cow<'_, [T]> {}

impl<T: Pak> MaxLen for Vec<T> {
    fn decode_max(reader: &mut Reader<'_>, max: usize) -> Result<Self, PakError> {
        decode_max_vec(reader, max)
    }

    fn max_len_count(&self) -> usize {
        self.len()
    }
}

impl<T: Pak> MaxLen for Box<[T]> {
    fn decode_max(reader: &mut Reader<'_>, max: usize) -> Result<Self, PakError> {
        decode_max_vec(reader, max).map(Vec::into_boxed_slice)
    }

    fn max_len_count(&self) -> usize {
        self.len()
    }
}

impl<T: Clone + Pak> MaxLen for Cow<'_, [T]> {
    fn decode_max(reader: &mut Reader<'_>, max: usize) -> Result<Self, PakError> {
        decode_max_vec(reader, max).map(Cow::Owned)
    }

    fn max_len_count(&self) -> usize {
        self.len()
    }
}

impl<T: Pak + Clone> Pak for Cow<'_, [T]> {
    const INLINE: usize = 24;
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("Cow<[_]>"));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        T::encode_slice(self, writer)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        T::decode_vec(reader, usize::MAX).map(Cow::Owned)
    }
}

impl<T: Pak> Pak for Vec<T> {
    const ROW: Layout = Layout {
        list: true,
        ..Layout::PLAIN
    };

    #[inline]
    fn survey_row(&self, survey: &mut Survey<'_>) {
        survey.bytes(columns::length(self.len() as u64));
    }

    #[inline]
    fn initial_capacity(&self) -> usize {
        T::slice_capacity(self.len())
    }

    const INLINE: usize = 24;
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("Vec"));
        shape.item::<T>("item");
    }

    #[inline]
    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        T::encode_slice(self, writer)
    }

    #[inline]
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        T::decode_vec(reader, usize::MAX)
    }
}

impl<T: Pak> Pak for Box<[T]> {
    const INLINE: usize = 16;
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("Box<[_]>"));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        T::encode_slice(self, writer)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        T::decode_vec(reader, usize::MAX).map(Vec::into_boxed_slice)
    }
}

// Each decoded Arc or Rc gets its own counts. Allow for padding before the data
// and up to seven more bytes at the end for pointer alignment.
const fn shared_overhead<T>() -> usize {
    super::align_size(2 * 8, align_of::<T>()) + 7
}

macro_rules! shared {
    ($ptr:ident) => {
        text!(
            $ptr<str>,
            concat!(stringify!($ptr), "<str>"),
            16,
            Self::INLINE + shared_overhead::<u8>(),
            |text| Ok(text.into())
        );

        impl<T: Pak> Pak for $ptr<T> {
            const INLINE: usize = 8;
            const MEMORY: usize = Self::INLINE + shared_overhead::<T>();

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!("{}", stringify!($ptr)));
                shape.item::<T>("item");
            }

            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                writer.charge(T::INLINE.max(T::MEMORY));
                writer.nest::<T>(|writer| self.as_ref().encode_data(writer))
            }

            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                reader.charge_elements::<T>(1)?;
                reader.nest::<T, _>(T::decode_data).map($ptr::new)
            }
        }

        impl<T: Pak> Pak for $ptr<[T]> {
            const INLINE: usize = 16;
            const MEMORY: usize = Self::INLINE + shared_overhead::<T>();

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!("{}<[_]>", stringify!($ptr)));
                shape.item::<T>("item");
            }

            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                writer.charge(T::INLINE.saturating_mul(self.len()));
                T::encode_slice(self, writer)
            }

            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Self::decode_max(reader, usize::MAX)
            }
        }
        impl<T> Sealed for $ptr<[T]> {}
        impl<T: Pak> MaxLen for $ptr<[T]> {
            fn decode_max(reader: &mut Reader<'_>, max: usize) -> Result<Self, PakError> {
                let values = decode_max_vec(reader, max)?;

                // The Vec stays alive until the elements have moved into the new allocation.
                reader.charge(size_of_val(values.as_slice()))?;
                Ok($ptr::from(values))
            }

            fn max_len_count(&self) -> usize {
                self.len()
            }
        }
    };
}
#[cfg(target_has_atomic = "ptr")]
shared!(Arc);
shared!(Rc);

#[cfg(feature = "arrayvec")]
impl<T: Pak, const N: usize> Pak for ArrayVec<T, N> {
    const INLINE: usize = super::aggregate_size::<Self>(&[&[4, T::INLINE.saturating_mul(N)]]);

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("ArrayVec<_, {}>", N));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        T::encode_slice(self, writer)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Self::decode_max(reader, N)
    }
}
#[cfg(feature = "arrayvec")]
impl<T, const N: usize> Sealed for ArrayVec<T, N> {}
#[cfg(feature = "arrayvec")]
impl<T: Pak, const N: usize> MaxLen for ArrayVec<T, N> {
    fn decode_max(reader: &mut Reader<'_>, max: usize) -> Result<Self, PakError> {
        let values = decode_max_vec(reader, N.min(max))?;

        Ok(values.into_iter().collect())
    }

    fn max_len_count(&self) -> usize {
        self.len()
    }
}

impl<T: Pak> Pak for Option<T> {
    const ROW: Layout = Layout::fields(&[Layout::BITS, T::ROW]);

    #[inline]
    fn survey_row(&self, survey: &mut Survey<'_>) {
        survey.bits(1);
        match self {
            Some(value) => value.survey_row(survey),
            None => survey.index += T::ROW.numbers,
        }
    }

    #[inline]
    fn encode_row<const COLUMNS: bool>(
        &self,
        writer: &mut Writer,
        pack: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        pack.bits(writer, u64::from(self.is_some()), 1);
        match self {
            Some(value) => writer.write_field::<_, true>(value, pack),
            None => {
                pack.index += T::ROW.numbers;
                Ok(())
            }
        }
    }

    #[inline]
    fn decode_row<const COLUMNS: bool>(
        reader: &mut Reader<'_>,
        unpack: &mut Unpack<'_>,
    ) -> Result<Self, PakError> {
        if unpack.bits(1)? != 0 {
            return reader.read_field::<_, true>(unpack).map(Some);
        }

        unpack.index += T::ROW.numbers;
        Ok(None)
    }

    const INLINE: usize = super::aggregate_size::<Self>(&[&[], &[T::INLINE]]);

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("Option"));
        shape.item::<T>("Some");
    }

    #[inline]
    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        match self {
            Some(value) => {
                writer.bytes.push(1);
                writer.write(value)
            }
            None => {
                writer.bytes.push(0);
                Ok(())
            }
        }
    }

    #[inline]
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        match reader.byte()? {
            0 => Ok(None),
            1 => reader.read().map(Some),
            value => Err(PakError::from(super::PakReason::InvalidOptionTag(value))),
        }
    }
}

impl<T: Pak, E: Pak> Pak for Result<T, E> {
    const INLINE: usize = super::aggregate_size::<Self>(&[&[T::INLINE], &[E::INLINE]]);

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("Result"));
        shape.item::<T>("Ok");
        shape.item::<E>("Err");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        match self {
            Ok(value) => {
                writer.bytes.push(0);
                writer.write(value)
            }
            Err(error) => {
                writer.bytes.push(1);
                writer.write(error)
            }
        }
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        match reader.byte()? {
            0 => reader.read().map(Ok),
            1 => reader.read().map(Err),
            value => Err(PakError::from(super::PakReason::InvalidResultTag(value))),
        }
    }
}

impl<T: Pak> Pak for Box<T> {
    const INLINE: usize = 8;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("Box"));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.charge(T::INLINE.max(T::MEMORY));
        writer.nest::<T>(|writer| self.as_ref().encode_data(writer))
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        reader.charge_elements::<T>(1)?;
        reader.nest::<T, _>(T::decode_data).map(Box::new)
    }
}

impl<T: Pak, const N: usize> Pak for [T; N] {
    const INLINE: usize = T::INLINE.saturating_mul(N);
    const ROW: Layout = Layout {
        fixed: fixed::Row::array::<T, N>(),
        ..Layout::PLAIN
    };

    #[inline(always)]
    fn encode_row<const COLUMNS: bool>(
        &self,
        writer: &mut Writer,
        pack: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        T::encode_fixed(self, writer, pack)
    }

    #[inline(always)]
    fn decode_row<const COLUMNS: bool>(
        reader: &mut Reader<'_>,
        unpack: &mut Unpack<'_>,
    ) -> Result<Self, PakError> {
        T::decode_fixed(reader, unpack)
    }

    #[inline(always)]
    fn encode_fixed(
        values: &[Self],
        writer: &mut Writer,
        pack: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        T::encode_fixed(values.as_flattened(), writer, pack)
    }

    #[inline(always)]
    fn decode_fixed<const M: usize>(
        reader: &mut Reader<'_>,
        unpack: &mut Unpack<'_>,
    ) -> Result<[Self; M], PakError> {
        T::decode_nested(reader, unpack)
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("[_; {}]", N));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        T::encode_array(self, writer)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        T::decode_array(reader)
    }
}

macro_rules! tuple {
    ($(($($ty:ident:$index:tt),+)),* $(,)?) => { $(
        impl<$($ty: Pak),+> Pak for ($($ty,)+) {
            const INLINE: usize = super::aggregate_size::<Self>(&[&[$($ty::INLINE),+]]);

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!("tuple"));
                $(shape.item::<$ty>(stringify!($index));)+
            }

            fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
                $(
                    if let Err(error) = writer.write(&self.$index) {
                        return Err(error.field("tuple", stringify!($index)));
                    }
                )+

                Ok(())
            }

            fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
                Ok(($(
                    match reader.read::<$ty>() {
                        Ok(value) => value,
                        Err(error) => return Err(error.field("tuple", stringify!($index))),
                    },
                )+))
            }
        }
    )* };
}
tuple!(
    (A:0),
    (A:0,B:1),
    (A:0,B:1,C:2),
    (A:0,B:1,C:2,D:3),
    (A:0,B:1,C:2,D:3,E:4),
    (A:0,B:1,C:2,D:3,E:4,F:5),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8,J:9),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8,J:9,K:10),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8,J:9,K:10,L:11)
);

impl<T: Pak> Pak for VecDeque<T> {
    const INLINE: usize = 32;
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("VecDeque"));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.length(self.len());
        let (first, second) = self.as_slices();

        for values in [first, second] {
            writer.write_elements(values, |writer, value| {
                writer.nest::<T>(|writer| value.encode_data(writer))
            })?;
        }

        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let count = reader.length()?;

        // Two slices can't share columns, so a VecDeque always stays in rows.
        reader
            .read_elements(count, |reader| reader.nest::<T, _>(T::decode_data))
            .map(VecDeque::from)
    }
}

// A node has eleven slots and can be just under half full.
pub(super) fn tree_slots(count: usize) -> usize {
    match count {
        0 => 0,
        _ => count.saturating_mul(3).max(11),
    }
}

// std keeps an eighth of the table free and rounds up to a power of two, with at least four.
#[cfg(feature = "std")]
pub(super) fn hash_slots(count: usize) -> usize {
    match count {
        0 => 0,
        _ => count
            .saturating_mul(8)
            .div_ceil(7)
            .checked_next_power_of_two()
            .unwrap_or(usize::MAX)
            .max(4),
    }
}

// The 16 pays for the edges in a BTree and the control bytes in a HashMap.
fn table_memory<T>(slots: usize, slot: usize) -> usize {
    slots.saturating_mul(slot.max(align_of::<T>()).saturating_add(16))
}

impl<T: Pak + Ord> Pak for BTreeSet<T> {
    const INLINE: usize = 24;
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("BTreeSet"));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.charge(table_memory::<T>(tree_slots(self.len()), T::INLINE));
        writer.length(self.len());
        self.iter().try_for_each(|value| writer.write_slot(value))
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let count = reader.length()?;
        reader.charge(table_memory::<T>(tree_slots(count), size_of::<T>()))?;
        let mut values = BTreeSet::new();

        for _ in 0..count {
            values.insert(reader.read_slot()?);
        }

        Ok(values)
    }
}

impl<K: Pak + Ord, V: Pak> Pak for BTreeMap<K, V> {
    const INLINE: usize = 24;
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("BTreeMap"));
        shape.item::<K>("key");
        shape.item::<V>("value");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.charge(table_memory::<(K, V)>(
            tree_slots(self.len()),
            <(K, V)>::INLINE,
        ));
        writer.length(self.len());

        for (key, value) in self {
            writer.write_slot(key)?;
            writer.write_slot(value)?;
        }

        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let count = reader.length()?;
        reader.charge(table_memory::<(K, V)>(
            tree_slots(count),
            size_of::<(K, V)>(),
        ))?;
        let mut values = BTreeMap::new();

        for _ in 0..count {
            values.insert(reader.read_slot()?, reader.read_slot()?);
        }

        Ok(values)
    }
}

#[cfg(feature = "std")]
impl<K, V, H> Pak for HashMap<K, V, H>
where
    K: Pak + Eq + Hash,
    V: Pak,
    H: BuildHasher + Default,
{
    const INLINE: usize = 32usize.saturating_add(super::opaque_size::<H>());
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("HashMap"));
        shape.item::<K>("key");
        shape.item::<V>("value");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.charge(table_memory::<(K, V)>(
            hash_slots(self.len()),
            <(K, V)>::INLINE,
        ));
        writer.length(self.len());

        for (key, value) in self {
            writer.write_slot(key)?;
            writer.write_slot(value)?;
        }

        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let count = reader.length()?;
        reader.charge(table_memory::<(K, V)>(
            hash_slots(count),
            size_of::<(K, V)>(),
        ))?;
        let mut values = HashMap::with_hasher(H::default());
        if let Err(error) = values.try_reserve(count) {
            return Err(PakReason::Allocation { count, error }.into());
        }

        for _ in 0..count {
            values.insert(reader.read_slot()?, reader.read_slot()?);
        }

        Ok(values)
    }
}

#[cfg(feature = "std")]
impl<T, H> Pak for HashSet<T, H>
where
    T: Pak + Eq + Hash,
    H: BuildHasher + Default,
{
    const INLINE: usize = 32usize.saturating_add(super::opaque_size::<H>());
    const MEMORY: usize = 0;

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("HashSet"));
        shape.item::<T>("item");
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.charge(table_memory::<T>(hash_slots(self.len()), T::INLINE));
        writer.length(self.len());
        self.iter().try_for_each(|value| writer.write_slot(value))
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let count = reader.length()?;
        reader.charge(table_memory::<T>(hash_slots(count), size_of::<T>()))?;
        let mut values = HashSet::with_hasher(H::default());
        if let Err(error) = values.try_reserve(count) {
            return Err(PakReason::Allocation { count, error }.into());
        }

        for _ in 0..count {
            values.insert(reader.read_slot()?);
        }

        Ok(values)
    }
}
