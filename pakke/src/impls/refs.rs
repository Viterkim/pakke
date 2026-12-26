use super::boxes::shared_size;
use crate::{
    Defaults, Encode, Failed, Guard, Held, MaxLen, Most, Pak, PakError, Parts, Reader, Shape, Sink,
    Slots, Source, Walk, Writer, opaque_size,
    sealed::Sealed,
    slot,
    table::{Group, write},
};
use alloc::{borrow::Cow, vec::Vec};
use arrayvec::ArrayVec;
use core::slice;

// Pass on every const. With the default for one of them the bytes aren't the same as for a `T`.
impl<T: Encode> Encode for &T {
    type Bytes = T::Bytes;

    const SHOWS: bool = T::SHOWS;
    const INLINE: usize = crate::inline::<T>();
    const MEMORY: usize = T::MEMORY;
    const VERSION: usize = T::VERSION;
    const STACK: usize = T::STACK;
    const SLOTS: Slots = T::SLOTS;
    const ITEMS: Slots = T::ITEMS;
    const HANDWRITTEN: bool = T::HANDWRITTEN;
    const MAX_BYTES: usize = T::MAX_BYTES;
    const MAX_ITEMS: usize = T::MAX_ITEMS;
    const MOST: Most = T::MOST;
    const SECRET: bool = T::SECRET;
    const BORROWS: bool = true;
    const SENT_ONLY: bool = true;
    const ALIGN: usize = T::ALIGN;
    const BYTE: bool = T::BYTE;
    const FLAT: bool = T::FLAT;
    const BULK: bool = T::BULK;
    const CHUNK: usize = T::CHUNK;
    const MIN_ROWS: usize = T::MIN_ROWS;

    fn name() -> &'static str {
        T::name()
    }

    fn wire_shape(shape: &mut impl Shape) {
        T::wire_shape(shape);
    }

    fn open_shape(shape: &mut impl Shape) {
        T::open_shape(shape);
    }

    fn columns(walk: &mut dyn Walk) {
        T::columns(walk);
    }

    fn items(walk: &mut dyn Walk) {
        T::items(walk);
    }

    #[inline]
    fn initial_capacity(&self) -> usize {
        T::initial_capacity(self)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        T::put_in(self, sink)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_open<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        T::put_open(self, sink)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_block<'v>(
        rows: impl Iterator<Item = &'v Self> + Clone,
        block: &mut write::Block<'_>,
    ) -> Result<(), PakError>
    where
        Self: 'v,
    {
        T::put_block(rows.copied(), block)
    }

    #[inline]
    fn put_rows(values: &[Self], table: &mut write::Table, depth: usize) -> Result<(), PakError> {
        if const { T::BULK } {
            return values
                .iter()
                .try_for_each(|&value| T::put_rows(slice::from_ref(value), table, depth));
        }
        table.extend(values, depth)
    }

    fn put_list(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        if const { T::BULK } {
            return together(values, writer, T::put_list);
        }
        writer.rows(values)
    }

    fn put_flat(rows: usize, values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        together(values, writer, |values, writer| {
            T::put_flat(rows, values, writer)
        })
    }

    fn put_deque<S: Sink>(first: &[Self], second: &[Self], sink: &mut S) -> Result<(), PakError> {
        sink.list(&[first, second].concat(), const { slot::<Self>() })
    }

    #[inline]
    fn put_array<S: Sink, const N: usize>(
        values: &[Self; N],
        sink: &mut S,
    ) -> Result<(), PakError> {
        if const { !T::BULK || size_of::<T>() > 8 } {
            return sink.array(values);
        }

        let mut copies = ArrayVec::<T, N>::new();
        let mut copies = Guard::new(
            &mut copies,
            |values, secret| values.iter_mut().for_each(|value| value.wipe(secret)),
            sink.is_secret(),
        );
        copies.extend(values.iter().filter_map(|value| T::copy(value)));

        match <&[T; N]>::try_from(copies.as_slice()) {
            Ok(values) => T::put_array(values, sink),
            Err(_) => sink.array(values),
        }
    }

    fn copy(&self) -> Option<Self> {
        Some(*self)
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        T::encode_data(self, writer)
    }
}
impl<T: Encode> Sealed for &T {}
impl<T: MaxLen> MaxLen for &T {
    const UNIT: &'static str = T::UNIT;
    const HELD: Held = T::HELD;

    #[inline]
    fn max_len_count(&self) -> usize {
        T::max_len_count(self)
    }

    fn count_in(reader: &mut Reader<'_>) -> Result<usize, PakError> {
        T::count_in(reader)
    }

    fn count_open(reader: &mut Reader<'_>) -> Result<usize, PakError> {
        T::count_open(reader)
    }

    #[inline]
    fn put_max<S: Sink>(&self, sink: &mut S, max: usize) -> Result<(), PakError> {
        T::put_max(self, sink, max)
    }
}

fn together<T: Encode>(
    values: &[&T],
    writer: &mut Writer,
    put: impl FnOnce(&[T], &mut Writer) -> Result<(), PakError>,
) -> Result<(), PakError> {
    let mut copies = Vec::with_capacity(values.len());
    let mut copies = Guard::new(
        &mut copies,
        |values: &mut Vec<T>, secret| values.iter_mut().for_each(|value| value.wipe(secret)),
        writer.is_secret(),
    );

    copies.extend(values.iter().filter_map(|value| T::copy(value)));
    put(&copies, writer)
}

/// Borrowed when you send it and owned when you read it, so one struct does for both ends.
impl<T: Encode + Clone> Encode for Cow<'_, T> {
    type Bytes = T::Bytes;

    const SHOWS: bool = T::SHOWS;
    const INLINE: usize = match opaque_size::<Self>() > T::INLINE {
        true => opaque_size::<Self>(),
        false => T::INLINE,
    };
    const STACK: usize = T::STACK;
    const SLOTS: Slots = T::SLOTS;
    const MAX_BYTES: usize = T::MAX_BYTES;
    const MAX_ITEMS: usize = T::MAX_ITEMS;
    const MOST: Most = T::MOST.inside();
    const HANDWRITTEN: bool = false;
    const SECRET: bool = T::SECRET;
    const BORROWS: bool = T::BORROWS;
    const SENT_ONLY: bool = T::SENT_ONLY;
    const ALIGN: usize = T::ALIGN;
    const DEFAULTS: &'static [(usize, usize)] = T::DEFAULTS;
    const RESETS: &'static [(usize, usize)] = T::RESETS;
    const SKIPS: bool = T::SKIPS;
    const WAS: &'static [(usize, usize, &'static str)] = T::WAS;

    fn name() -> &'static str {
        T::name()
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.alias::<T>(None);
    }

    fn open_shape(shape: &mut impl Shape) {
        T::open_shape(shape);
    }

    fn columns(walk: &mut dyn Walk) {
        T::columns(walk);
    }

    fn own_defaults(defaults: &mut Defaults<'_>) -> Result<(), PakError> {
        T::own_defaults(defaults)
    }

    #[inline]
    fn initial_capacity(&self) -> usize {
        T::initial_capacity(self)
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        T::put_in(self, sink)
    }

    #[inline]
    fn put_open<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        T::put_open(self, sink)
    }

    #[cfg(feature = "zeroize")]
    fn wipe(&mut self, secret: bool) {
        if let Cow::Owned(value) = self {
            value.wipe(secret);
        }
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        self.put_in(writer)
    }
}
impl<T: Pak + Clone> Pak for Cow<'_, T> {
    fn parts(parts: &mut impl Parts) {
        T::parts(parts);
    }

    fn defaults(defaults: &mut Defaults<'_>) -> Result<(), PakError> {
        T::defaults(defaults)
    }

    fn try_field(at: (usize, usize), reader: &mut Reader<'_>) -> Result<(), Failed> {
        T::try_field(at, reader)
    }

    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        T::get_from(source).map(Cow::Owned)
    }

    #[inline]
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        T::get_open(source).map(Cow::Owned)
    }

    through!(decode);
}

impl<T: Encode> Encode for &[T] {
    type Bytes = T::Bytes;

    const SHOWS: bool = T::SHOWS;
    const INLINE: usize = shared_size::<T>(16);
    const SLOTS: Slots = Slots::LIST;
    const MOST: Most = <Vec<T>>::MOST;
    const BORROWS: bool = true;
    const SENT_ONLY: bool = true;

    fn name() -> &'static str {
        <Vec<T>>::name()
    }

    fn wire_shape(shape: &mut impl Shape) {
        <Vec<T>>::wire_shape(shape);
    }

    fn columns(walk: &mut dyn Walk) {
        walk.list(Group::list::<T>(slot::<T>()));
    }

    #[inline]
    fn initial_capacity(&self) -> usize {
        let item = T::INLINE.min(8) + usize::from(T::HANDWRITTEN);
        let bytes = self.len().saturating_mul(item);
        bytes.min(4096) + 4
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        sink.list::<T>(self, const { slot::<T>() })
    }

    through!(encode);
}
impl<T: Encode> Sealed for &[T] {}
impl<T: Encode> MaxLen for &[T] {
    const HELD: Held = <Vec<T>>::HELD;

    #[inline]
    fn max_len_count(&self) -> usize {
        self.len()
    }

    fn count_in(reader: &mut Reader<'_>) -> Result<usize, PakError> {
        <Vec<T>>::count_in(reader)
    }
}
