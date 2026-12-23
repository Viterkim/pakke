use super::boxes::shared_size;
use crate::{
    Encode, Guard, MaxLen, PakError, Shape, Sink, Slots, Walk, Writer,
    sealed::Sealed,
    slot,
    table::{Group, write},
};
use alloc::vec::Vec;
use arrayvec::ArrayVec;
use core::slice;

/// Everything about it is what it points at, or it wouldn't have the same bytes.
impl<T: Encode> Encode for &T {
    const INLINE: usize = crate::inline::<T>();
    const MEMORY: usize = T::MEMORY;
    const VERSION: usize = T::VERSION;
    const STACK: usize = T::STACK;
    const SLOTS: Slots = T::SLOTS;
    const ITEMS: Slots = T::ITEMS;
    const HANDWRITTEN: bool = T::HANDWRITTEN;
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
        // Only numbers do something else with an array of them.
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

    #[inline]
    fn max_len_count(&self) -> usize {
        T::max_len_count(self)
    }
}

/// A list of numbers goes out as one piece of memory, so they have to sit next to each other first.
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

impl<T: Encode> Encode for &[T] {
    const INLINE: usize = shared_size::<T>(16);
    const SLOTS: Slots = Slots::LIST;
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
        let bytes = self.len().saturating_mul(T::INLINE.min(8));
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
    #[inline]
    fn max_len_count(&self) -> usize {
        self.len()
    }
}
