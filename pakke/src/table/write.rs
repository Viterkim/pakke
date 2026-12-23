use super::{
    ARRAY_BYTES, BLOCK, Columns, GROUP_MEMORY, Group, Kind, LENGTH, Lane, Slots, Unit, Walk,
    plan::{Blocks, write_numbers},
    table_memory,
};
use crate::{Encode, Entry, Number, PakError, Sink, Writer, deeper, encode::foreign, levels};
use alloc::vec::Vec;
use core::mem;

/// Rows on the way out, 64 at a time with each column on its own.
#[derive(Default)]
pub struct Table {
    pub units: Vec<Unit>,
    pub rows: usize,
    /// What the rows need on top of their size.
    pub memory: u64,
    pub groups: Vec<Self>,
    pub texts: Vec<Vec<u8>>,
    pub streams: Vec<Writer>,
    /// `explain` asks where the secrets are.
    pub places: bool,
}

/// Where one row goes. Every field takes its slots off the front, so the next one finds its own.
pub struct Gather<'a> {
    units: &'a mut [Unit],
    groups: &'a mut [Table],
    texts: &'a mut [Vec<u8>],
    streams: &'a mut [Writer],
    variants: &'a mut [Table],
    memory: &'a mut u64,
    row: usize,
    depth: usize,
}

/// Up to 64 rows with only numbers in them. Every field takes its units off the front and fills
/// them for all of the rows.
pub struct Block<'a> {
    units: &'a mut [Unit],
    memory: &'a mut u64,
    depth: usize,
}

impl Table {
    #[inline(never)]
    pub fn with_rows(slots: Slots, rows: usize) -> Self {
        Self {
            units: Vec::with_capacity(slots.units * rows.div_ceil(BLOCK)),
            ..Self::default()
        }
    }

    #[inline(never)]
    fn grow(&mut self, slots: Slots, depth: usize) {
        self.units.resize(self.units.len() + slots.units, [0; 8]);

        if self.rows == 0 {
            let places = self.places;
            self.groups.resize_with(slots.groups, || Self {
                places,
                ..Self::default()
            });
            self.texts
                .resize_with(slots.texts, || Vec::with_capacity(128));
            self.streams.resize_with(slots.streams, || {
                #[allow(unused_mut)]
                let mut stream = Writer::inside(depth);
                #[cfg(feature = "zeroize")]
                {
                    stream.bytes.places = places.then(Default::default);
                }
                stream
            });
        }
    }

    #[cfg_attr(fast, inline(always))]
    pub fn next(&mut self, slots: Slots, depth: usize) -> Gather<'_> {
        let row = self.rows % BLOCK;
        if row == 0 {
            self.grow(slots, depth);
        }
        self.rows += 1;

        let start = self.units.len() - slots.units;
        Gather {
            units: &mut self.units[start..],
            groups: &mut self.groups[..slots.groups],
            texts: &mut self.texts[..slots.texts],
            streams: &mut self.streams[..slots.streams],
            variants: &mut [],
            memory: &mut self.memory,
            row,
            depth,
        }
    }

    #[inline(never)]
    pub fn extend<T: Encode>(&mut self, values: &[T], depth: usize) -> Result<(), PakError> {
        let mut values = values;

        while !values.is_empty() {
            let row = self.rows % BLOCK;
            if row == 0 {
                self.grow(T::SLOTS, depth);
            }

            let (now, later) = values.split_at(values.len().min(BLOCK - row));
            let start = self.units.len() - T::SLOTS.units;
            let units = &mut self.units[start..][..T::SLOTS.units];
            let groups = &mut self.groups[..T::SLOTS.groups];
            let texts = &mut self.texts[..T::SLOTS.texts];
            let streams = &mut self.streams[..T::SLOTS.streams];

            for (index, value) in now.iter().enumerate() {
                value.put_in(&mut Gather {
                    units,
                    groups,
                    texts,
                    streams,
                    variants: &mut [],
                    memory: &mut self.memory,
                    row: row + index,
                    depth,
                })?;
            }

            self.rows += now.len();
            values = later;
        }

        Ok(())
    }

    /// The same for an empty table and one field at a time, when they're all numbers. That's a lot
    /// quicker, but not with text in there and not for the two or three in a list that's in a row.
    #[inline(never)]
    pub fn extend_blocks<T: Encode>(&mut self, values: &[T], depth: usize) -> Result<(), PakError> {
        for values in values.chunks(BLOCK) {
            self.grow(T::SLOTS, depth);

            let start = self.units.len() - T::SLOTS.units;
            let mut block = Block {
                units: &mut self.units[start..],
                memory: &mut self.memory,
                depth,
            };
            T::put_block(values.iter(), &mut block)?;
            self.rows += values.len();
        }

        Ok(())
    }

    #[inline(never)]
    pub fn extend_numbers<N: Number>(&mut self, values: &[N]) {
        let mut values = values;

        while !values.is_empty() {
            let row = self.rows % BLOCK;
            if row == 0 {
                self.grow(N::SLOTS, 0);
            }

            let (now, later) = values.split_at(values.len().min(BLOCK - row));
            let start = self.units.len() - N::SLOTS.units;
            let lanes = bytemuck::cast_slice_mut::<Unit, N::Lane>(&mut self.units[start..]);
            for (lane, value) in lanes[row..].iter_mut().zip(now) {
                *lane = value.lane();
            }

            self.rows += now.len();
            values = later;
        }
    }

    /// Ready for the next rows of a long list, with the memory it already has.
    #[inline(never)]
    pub fn clear(&mut self) {
        self.units.clear();
        self.rows = 0;
        self.memory = 0;
        self.groups.iter_mut().for_each(Self::clear);
        self.texts.iter_mut().for_each(Vec::clear);
        self.streams.clear();
    }

    /// Lists of arrays keep everything in one column, the rows here only count them.
    pub fn flat(&mut self, rows: usize) -> &mut Self {
        self.rows += rows;
        if self.groups.is_empty() {
            self.groups.push(Self {
                places: self.places,
                ..Self::default()
            });
        }
        &mut self.groups[0]
    }
}

impl<'a> Block<'a> {
    #[cfg_attr(fast, inline(always))]
    fn take(&mut self, units: usize) -> &'a mut [Unit] {
        let (mine, rest) = mem::take(&mut self.units).split_at_mut(units);
        self.units = rest;
        mine
    }

    /// One field of all the rows, `put` writes it for one of them.
    #[cfg_attr(fast, inline(always))]
    pub fn each<R>(
        &mut self,
        slots: Slots,
        rows: impl Iterator<Item = R>,
        mut put: impl FnMut(R, &mut Gather<'_>) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let units = self.take(slots.units);
        for (row, value) in rows.enumerate() {
            put(
                value,
                &mut Gather {
                    units,
                    groups: &mut [],
                    texts: &mut [],
                    streams: &mut [],
                    variants: &mut [],
                    memory: self.memory,
                    row,
                    depth: self.depth,
                },
            )?;
        }
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    pub fn numbers<'v, N: Number + 'v>(&mut self, rows: impl Iterator<Item = &'v N>) {
        let lanes = bytemuck::cast_slice_mut::<Unit, N::Lane>(self.take(N::SLOTS.units));
        for (lane, value) in lanes.iter_mut().zip(rows) {
            *lane = value.lane();
        }
    }
}

impl<'a> Gather<'a> {
    #[cfg_attr(fast, inline(always))]
    fn lane<L: Lane>(&mut self, value: L) {
        let units = mem::take(&mut self.units);
        let Some((mine, rest)) = units.split_at_mut_checked(size_of::<L>()) else {
            return;
        };

        self.units = rest;
        bytemuck::cast_slice_mut::<Unit, L>(mine)[self.row % BLOCK] = value;
    }

    #[cfg_attr(fast, inline(always))]
    fn group(&mut self) -> Result<&'a mut Table, PakError> {
        let groups = mem::take(&mut self.groups);
        let (group, rest) = groups.split_first_mut().ok_or_else(misplaced)?;

        self.groups = rest;
        Ok(group)
    }

    #[cfg_attr(fast, inline(always))]
    fn length(&mut self, length: usize) -> Result<(), PakError> {
        let Ok(length) = u32::try_from(length) else {
            return Err(PakError::too_long());
        };
        self.lane(length);
        Ok(())
    }
}

// The slots come from the same type as the fields, so nobody gets here.
#[cold]
fn misplaced() -> PakError {
    PakError::invalid("the type doesn't match its columns", None)
}

impl<'a> Sink for Gather<'a> {
    type Outer = Self;

    #[cfg_attr(fast, inline(always))]
    fn stream(&mut self) -> Result<&mut Writer, PakError> {
        let streams = mem::take(&mut self.streams);
        let (writer, rest) = streams.split_first_mut().ok_or_else(misplaced)?;

        self.streams = rest;
        Ok(writer)
    }

    #[cfg_attr(fast, inline(always))]
    fn is_secret(&self) -> bool {
        false
    }

    #[cfg_attr(fast, inline(always))]
    fn charge(&mut self, bytes: usize) {
        *self.memory = self.memory.saturating_add(bytes as u64);
    }

    #[inline]
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        let (result, memory) = foreign(self.depth, false, run);
        *self.memory = self.memory.saturating_add(memory);
        result
    }

    #[cfg_attr(fast, inline(always))]
    fn number<N: Number>(&mut self, value: N) {
        self.lane(value.lane());
    }

    #[cfg_attr(fast, inline(always))]
    fn wide(&mut self, value: u128) {
        self.lane(value as u64);
        self.lane((value >> 64) as u64);
    }

    #[cfg_attr(fast, inline(always))]
    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self, tag: usize) {
        if const { Kind::tag(VARIANTS).bytes == 1 } {
            self.lane(tag as u8);
        } else {
            self.lane(tag as u32);
        }

        let groups = mem::take(&mut self.groups);
        if let Some((variants, rest)) = groups.split_at_mut_checked(GROUPS) {
            self.variants = variants;
            self.groups = rest;
        }
    }

    #[cfg_attr(fast, inline(always))]
    fn enter(&mut self, group: usize, slots: Slots) -> Result<Self, PakError> {
        let variants = mem::take(&mut self.variants);
        let table = variants.get_mut(group).ok_or_else(misplaced)?;
        let inner = table.next(slots, self.depth);

        Ok(mem::replace(self, inner))
    }

    #[cfg_attr(fast, inline(always))]
    fn leave(&mut self, outer: Self) {
        *self = outer;
    }

    #[cfg_attr(fast, inline(always))]
    fn text(&mut self, text: &str) -> Result<(), PakError> {
        self.length(text.len())?;

        let texts = mem::take(&mut self.texts);
        let (mine, rest) = texts.split_first_mut().ok_or_else(misplaced)?;
        self.texts = rest;
        push_text(mine, text.as_bytes());
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn list<T: Encode>(&mut self, values: &[T], _: usize) -> Result<(), PakError> {
        self.length(values.len())?;

        let table = self.group()?;
        if values.is_empty() {
            return Ok(());
        }
        T::put_rows(values, table, deeper(self.depth, const { levels::<T>() })?)
    }

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        entries: impl Iterator<Item = E>,
        _: usize,
    ) -> Result<(), PakError> {
        self.length(count)?;

        let table = self.group()?;
        let depth = if count == 0 {
            self.depth
        } else {
            deeper(self.depth, const { levels::<E::Row>() })?
        };
        for entry in entries {
            entry.put_row(table, depth)?;
        }
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn boxed<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        let table = self.group()?;
        let depth = deeper(self.depth, const { levels::<T>() })?;

        value.put_in(&mut table.next(T::SLOTS, depth))
    }

    #[cfg_attr(fast, inline(always))]
    fn array<T: Encode, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        if const { T::SLOTS.fits_row(N) } {
            return values.iter().try_for_each(|value| value.put_in(self));
        }

        let depth = self.depth;
        T::put_rows(values, self.group()?, depth)
    }

    #[cfg_attr(fast, inline(always))]
    fn numbers<T: Number, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        self.array(values)
    }

    #[cfg_attr(fast, inline(always))]
    fn bytes<const N: usize>(&mut self, bytes: &[u8; N]) -> Result<(), PakError> {
        match N {
            0..=4 => bytes.iter().for_each(|&byte| self.lane(byte)),
            5..=ARRAY_BYTES => {
                let (words, last) = bytes.as_chunks();
                words
                    .iter()
                    .for_each(|&word| self.lane(u64::from_le_bytes(word)));

                if !last.is_empty() {
                    let mut word = [0; 8];
                    word[..last.len()].copy_from_slice(last);
                    self.lane(u64::from_le_bytes(word));
                }
            }
            _ => self.group()?.extend_numbers(bytes),
        }
        Ok(())
    }
}

/// Most of them are a word or a name, calling memcpy for each took longer than copying them.
#[cfg_attr(fast, inline(always))]
fn push_text(into: &mut Vec<u8>, text: &[u8]) {
    let length = text.len();
    if length > 16 {
        return into.extend_from_slice(text);
    }

    // The first and the last few, for most lengths some are in both.
    let ends = if let (Some(first), Some(last)) = (text.first_chunk(), text.last_chunk()) {
        let last = u128::from(u64::from_le_bytes(*last));
        u128::from(u64::from_le_bytes(*first)) | last << (8 * (length - 8))
    } else if let (Some(first), Some(last)) = (text.first_chunk(), text.last_chunk()) {
        let last = u64::from(u32::from_le_bytes(*last));
        u128::from(u64::from(u32::from_le_bytes(*first)) | last << (8 * (length - 4)))
    } else if let [first, .., last] = text {
        let middle = u32::from(text[length / 2]) << (8 * (length / 2));
        u128::from(u32::from(*first) | middle | u32::from(*last) << (8 * (length - 1)))
    } else {
        u128::from(text.first().copied().unwrap_or(0))
    };

    let end = into.len() + length;
    into.extend_from_slice(&ends.to_le_bytes());
    into.truncate(end);
}

/// Writes all the columns of a table, the number of rows is up to whoever wrote the rest. You get
/// what it needs on the other end while it's read.
#[inline(never)]
pub fn finish(table: &mut Table, columns: Columns, writer: &mut Writer) -> Result<usize, PakError> {
    if table.rows == 0 {
        return Ok(0);
    }

    let stride = table.units.len() / table.rows.div_ceil(BLOCK);
    writer.memory = writer.memory.saturating_add(table.memory);
    let mut finish = Finish {
        table,
        writer,
        stride,
        unit: 0,
        group: 0,
        text: 0,
        stream: 0,
        memory: table_memory(stride),
        error: None,
    };
    columns(&mut finish);

    // Whatever the rows put in there has to be out, or it's gone.
    let done = finish.unit == stride
        && finish.group == finish.table.groups.len()
        && finish.text == finish.table.texts.len()
        && finish.stream == finish.table.streams.len();
    match finish.error {
        Some(error) => Err(error),
        None if done => Ok(finish.memory),
        None => Err(misplaced()),
    }
}

struct Finish<'a> {
    table: &'a mut Table,
    writer: &'a mut Writer,
    stride: usize,
    unit: usize,
    group: usize,
    text: usize,
    stream: usize,
    memory: usize,
    error: Option<PakError>,
}
impl Finish<'_> {
    fn numbers<L: Lane>(&mut self, kind: Kind) {
        let lanes = size_of::<Unit>() / size_of::<L>();
        let units = self.table.units.get(self.unit..).unwrap_or_default();
        let blocks = Blocks::<L> {
            values: bytemuck::cast_slice(units),
            stride: self.stride * lanes,
            count: self.table.rows,
        };
        write_numbers(&blocks, kind, &mut self.writer.bytes);
    }

    fn child(&mut self, group: Group) {
        self.group += 1;
        let Some(table) = self.table.groups.get_mut(self.group - 1) else {
            return;
        };

        let memory = group.item.saturating_mul(table.rows);
        self.writer.charge(memory.saturating_add(GROUP_MEMORY));
        match finish(table, group.columns, self.writer) {
            Ok(memory) => self.memory = self.memory.saturating_add(memory),
            Err(error) => {
                self.error.get_or_insert(error);
            }
        }
    }
}
impl Walk for Finish<'_> {
    fn fields(&mut self, _: &'static str, fields: &[(&'static str, Columns)]) {
        for (_, columns) in fields {
            columns(self);
        }
    }

    fn number(&mut self, kind: Kind) {
        match kind.bytes {
            1 => self.numbers::<u8>(kind),
            2 => self.numbers::<u16>(kind),
            4 => self.numbers::<u32>(kind),
            _ => self.numbers::<u64>(kind),
        }
        self.unit += kind.units();
    }

    fn text(&mut self) {
        self.number(LENGTH);
        if let Some(text) = self.table.texts.get(self.text) {
            self.writer.bytes.extend_from_slice(text);
        }
        self.text += 1;
    }

    fn stream(&mut self) {
        if let Some(stream) = self.table.streams.get_mut(self.stream) {
            #[cfg(feature = "zeroize")]
            if stream.bytes.is_secret() {
                self.writer.mark_secret();
            }

            self.memory = self.memory.saturating_add(stream.tables);
            self.writer.memory = self.writer.memory.saturating_add(stream.memory);
            self.writer.slice(&stream.bytes);
            #[cfg(feature = "zeroize")]
            self.writer.bytes.place_all(&stream.bytes);
        }
        self.stream += 1;
    }

    fn variants(&mut self, count: usize, groups: &[(usize, Slots, Columns)]) {
        self.number(Kind::tag(count));
        for &(_, slots, columns) in groups {
            self.child(Group::variant(slots, columns));
        }
    }

    fn list(&mut self, items: Group) {
        self.number(LENGTH);
        self.child(items);
    }

    fn repeat(&mut self, _: usize, items: Group) {
        self.child(items);
    }
}
