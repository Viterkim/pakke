use super::{
    ARRAY_BYTES, BLOCK, Columns, Group, Kind, LENGTH, Lane, Slots, Unit, Walk, misplaced,
    plan::{Blocks, write_numbers},
    table_memory,
};
use crate::{Encode, Entry, Number, PakError, Sink, Writer, deeper, encode::foreign, levels};
use alloc::vec::Vec;
use core::mem;

const UNIT: usize = size_of::<Unit>();

enum Text {
    Bytes(Vec<u8>),
    Length(usize),
}

#[derive(Default)]
pub struct Table {
    pub units: Vec<Unit>,
    pub rows: usize,
    pub memory: u64,
    pub groups: Vec<Self>,
    texts: Vec<Text>,
    pub streams: Vec<Writer>,
    pub places: bool,
    pub sampling: bool,
    pub count_only: bool,
}

pub struct Gather<'a> {
    units: &'a mut [Unit],
    groups: &'a mut [Table],
    texts: &'a mut [Text],
    streams: &'a mut [Writer],
    variants: &'a mut [Table],
    memory: &'a mut u64,
    row: usize,
    depth: usize,
    max_len: usize,
}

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
        if self.rows != 0 {
            return;
        }

        let (places, sampling, count_only) = (self.places, self.sampling, self.count_only);
        self.groups.resize_with(slots.groups, || Self {
            places,
            sampling,
            count_only,
            ..Self::default()
        });
        self.texts.resize_with(slots.texts, || {
            if count_only {
                Text::Length(0)
            } else {
                Text::Bytes(Vec::with_capacity(128))
            }
        });
        self.streams.resize_with(slots.streams, || {
            let mut stream = Writer::inside(depth);
            stream.sampling = sampling;
            stream.count_only = count_only;
            #[cfg(feature = "zeroize")]
            {
                stream.bytes.places = places.then(Default::default);
            }
            stream
        });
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
            max_len: usize::MAX,
        }
    }

    #[inline(never)]
    pub fn extend<T: Encode>(&mut self, mut values: &[T], depth: usize) -> Result<(), PakError> {
        while !values.is_empty() {
            let row = self.rows % BLOCK;
            if row == 0 {
                self.grow(T::SLOTS, depth);
            }

            let (block, rest) = values.split_at(values.len().min(BLOCK - row));
            let start = self.units.len() - T::SLOTS.units;
            let units = &mut self.units[start..];
            let groups = &mut self.groups[..T::SLOTS.groups];
            let texts = &mut self.texts[..T::SLOTS.texts];
            let streams = &mut self.streams[..T::SLOTS.streams];

            for (index, value) in block.iter().enumerate() {
                value.put_in(&mut Gather {
                    units,
                    groups,
                    texts,
                    streams,
                    variants: &mut [],
                    memory: &mut self.memory,
                    row: row + index,
                    depth,
                    max_len: usize::MAX,
                })?;
            }

            self.rows += block.len();
            values = rest;
        }

        Ok(())
    }

    /// Only for numeric rows in an empty table. Always starts a new block.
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
    pub fn extend_numbers<N: Number>(&mut self, mut values: &[N]) {
        if values.len() >= BLOCK
            && self.rows.is_multiple_of(BLOCK)
            && let Some(lanes) = N::lanes(values)
        {
            let (units, _) = bytemuck::cast_slice::<N::Lane, u8>(lanes).as_chunks::<UNIT>();
            let full = values.len() / BLOCK * BLOCK;
            self.units.extend(
                units
                    .iter()
                    .take(full * size_of::<N::Lane>() / UNIT)
                    .map(|unit| bytemuck::pod_read_unaligned::<Unit>(unit)),
            );
            self.rows += full;
            values = &values[full..];
        }

        while !values.is_empty() {
            let row = self.rows % BLOCK;
            if row == 0 {
                self.grow(N::SLOTS, 0);
            }

            let (block, rest) = values.split_at(values.len().min(BLOCK - row));
            let start = self.units.len() - N::SLOTS.units;
            let lanes = bytemuck::cast_slice_mut::<Unit, N::Lane>(&mut self.units[start..]);
            for (lane, value) in lanes[row..].iter_mut().zip(block) {
                *lane = value.lane();
            }

            self.rows += block.len();
            values = rest;
        }
    }

    #[inline(never)]
    pub fn clear(&mut self) {
        self.units.clear();
        self.rows = 0;
        self.memory = 0;
        self.groups.iter_mut().for_each(Self::clear);
        for text in &mut self.texts {
            match text {
                Text::Bytes(bytes) => bytes.clear(),
                Text::Length(length) => *length = 0,
            }
        }
        self.streams.clear();
    }

    pub fn flat(&mut self, rows: usize) -> &mut Self {
        self.rows += rows;
        if self.groups.is_empty() {
            self.groups.push(Self {
                places: self.places,
                count_only: self.count_only,
                ..Self::default()
            });
        }
        &mut self.groups[0]
    }
}

impl<'a> Block<'a> {
    #[cfg_attr(fast, inline(always))]
    fn take(&mut self, count: usize) -> &'a mut [Unit] {
        let (units, rest) = mem::take(&mut self.units).split_at_mut(count);
        self.units = rest;
        units
    }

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
                    max_len: usize::MAX,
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
        let Some((column, rest)) = units.split_at_mut_checked(size_of::<L>()) else {
            return;
        };

        self.units = rest;
        bytemuck::cast_slice_mut::<Unit, L>(column)[self.row % BLOCK] = value;
    }

    #[cfg_attr(fast, inline(always))]
    fn group(&mut self) -> Result<&'a mut Table, PakError> {
        self.groups.split_off_first_mut().ok_or_else(misplaced)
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

impl<'a> Sink for Gather<'a> {
    type Outer = Self;

    #[cfg_attr(fast, inline(always))]
    fn max(&mut self) -> &mut usize {
        &mut self.max_len
    }

    #[inline]
    fn sized(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let writer = self.streams.split_off_first_mut().ok_or_else(misplaced)?;
        writer.max_len = self.max_len;

        let start = writer.position();
        put(writer)?;
        self.length(writer.position() - start)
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
        let mut inner = table.next(slots, self.depth);
        inner.max_len = self.max_len;

        Ok(mem::replace(self, inner))
    }

    #[cfg_attr(fast, inline(always))]
    fn leave(&mut self, outer: Self) {
        *self = outer;
    }

    #[cfg_attr(fast, inline(always))]
    fn text(&mut self, text: &str) -> Result<(), PakError> {
        self.check_max(text.len(), "bytes")?;
        self.length(text.len())?;

        match self.texts.split_off_first_mut().ok_or_else(misplaced)? {
            Text::Bytes(bytes) => push_text(bytes, text.as_bytes()),
            Text::Length(length) => *length += text.len(),
        }
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn list<T: Encode>(&mut self, values: &[T], _: usize) -> Result<(), PakError> {
        self.check_max(values.len(), "values")?;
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

        T::put_rows(values, self.group()?, self.depth)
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

// For short strings the overlapping copies are faster than a call to memcpy.
#[cfg_attr(fast, inline(always))]
fn push_text(into: &mut Vec<u8>, text: &[u8]) {
    let length = text.len();
    if length > 16 {
        return into.extend_from_slice(text);
    }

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
        write_numbers(&blocks, kind, self.writer);
    }

    fn child(&mut self, group: Group) {
        self.group += 1;
        let Some(table) = self.table.groups.get_mut(self.group - 1) else {
            return;
        };

        self.writer.charge(group.memory(table.rows));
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
        match self.table.texts.get(self.text) {
            Some(Text::Bytes(bytes)) => {
                self.writer.reserve(bytes.len());
                self.writer.bytes.extend_from_slice(bytes);
            }
            Some(Text::Length(length)) => self.writer.skipped += length,
            None => (),
        }
        self.text += 1;
    }

    fn stream(&mut self) {
        self.number(LENGTH);
        if let Some(stream) = self.table.streams.get_mut(self.stream) {
            #[cfg(feature = "zeroize")]
            if stream.bytes.is_secret() {
                self.writer.mark_secret();
            }

            self.memory = self.memory.saturating_add(stream.tables);
            self.writer.memory = self.writer.memory.saturating_add(stream.memory);
            self.writer.items += stream.items;
            if self.writer.count_only {
                self.writer.skipped += stream.position();
            } else {
                self.writer.reserve(stream.bytes.len());
                self.writer.bytes.extend_from_slice(&stream.bytes);
                #[cfg(feature = "zeroize")]
                self.writer.bytes.append_secret_ranges(&stream.bytes);
            }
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
        if let Some(table) = self.table.groups.get(self.group)
            && items.counts
        {
            self.writer.items += table.rows as u64;
        }
        self.child(items);
    }

    fn repeat(&mut self, _: usize, items: Group) {
        self.child(items);
    }
}
