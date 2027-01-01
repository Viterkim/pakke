use super::{
    ARRAY_BYTES, BLOCK, Columns, Group, Kind, LENGTH, Lane, Slots, Unit, Walk, misplaced,
    plan::{Blocks, OneList, SPLITS, Split, write_numbers},
    table_memory,
};
use crate::{
    Encode, Entry, Limited, Limits, Number, PakError, Sink, Writer, deeper,
    encode::{Effort, Nested, Rules, foreign},
    levels,
    weigh::seen,
};
use alloc::{boxed::Box, vec::Vec};
use core::{cell::Cell, mem};

const UNIT: usize = size_of::<Unit>();
const SMALL: usize = 1024;

pub enum Text {
    Bytes(Vec<u8>),
    Length(usize),
}
impl Text {
    pub fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Length(length) => *length,
        }
    }
}

#[derive(Default)]
pub struct Table {
    pub units: Vec<Unit>,
    pub rows: usize,
    pub groups: Vec<Option<Box<Self>>>,
    pub texts: Vec<Text>,
    pub streams: Vec<Writer>,
    pub limits: Option<&'static Limits>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct How {
    pub count_only: bool,
    pub places: bool,
    pub effort: Effort,
}

#[derive(Default)]
pub struct Used {
    pub how: How,
    pub memory: Cell<u64>,
    pub runs_code: Cell<bool>,
    pub longer: Cell<usize>,
    pub rows: Cell<usize>,
    pub tables: Cell<usize>,
    pub is_sparse: Cell<bool>,
}
impl Used {
    pub fn new(how: How) -> Self {
        Self {
            how,
            ..Self::default()
        }
    }

    #[cfg_attr(fast, inline(always))]
    fn charge(&self, bytes: u64) {
        self.memory.set(self.memory.get().saturating_add(bytes));
    }

    fn add(&self, nested: &Nested) {
        self.charge(nested.memory);
        self.longer.set(self.longer.get() + nested.longer);
    }

    #[cfg_attr(fast, inline(always))]
    pub fn add_rows(&self, rows: usize) {
        self.rows.set(self.rows.get() + rows);
    }

    #[cold]
    #[inline(never)]
    fn add_table(&self) -> Result<Box<Table>, PakError> {
        let tables = self.tables.get() + 1;
        self.tables.set(tables);
        seen(BLOCK);

        let can_stop = cfg!(feature = "std") || !self.runs_code.get();
        if can_stop && tables > FEW_TABLES + self.rows.get() / ROWS_PER_TABLE {
            self.is_sparse.set(true);
            return Err(misplaced());
        }
        Ok(Box::default())
    }
}

const FEW_TABLES: usize = 128;
const ROWS_PER_TABLE: usize = 4;

#[derive(Clone, Copy)]
pub struct At<'a> {
    pub depth: usize,
    pub used: &'a Used,
}
impl At<'_> {
    #[cfg_attr(fast, inline(always))]
    fn deeper<T: Encode>(self) -> Result<Self, PakError> {
        Ok(Self {
            depth: deeper(self.depth, const { levels::<T>() })?,
            ..self
        })
    }
}

pub struct Gather<'a> {
    units: &'a mut [Unit],
    groups: &'a mut [Option<Box<Table>>],
    texts: &'a mut [Text],
    streams: &'a mut [Writer],
    variants: &'a mut [Option<Box<Table>>],
    row: usize,
    at: At<'a>,
    limits: Option<&'static Limits>,
}

pub struct Block<'a> {
    units: &'a mut [Unit],
    at: At<'a>,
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
    fn grow(&mut self, slots: Slots, at: At<'_>) {
        self.units.resize(self.units.len() + slots.units, [0; 8]);
        if self.rows != 0 {
            return;
        }

        let How {
            count_only,
            effort,
            places: _places,
        } = at.used.how;
        self.groups.resize_with(slots.groups, || None);
        self.texts.resize_with(slots.texts, || {
            if count_only {
                Text::Length(0)
            } else {
                Text::Bytes(Vec::with_capacity(128))
            }
        });
        self.streams.resize_with(slots.streams, || {
            let mut stream = Writer::inside(at.depth);
            stream.count_only = count_only;
            stream.effort = effort;
            #[cfg(feature = "zeroize")]
            {
                stream.bytes.places = _places.then(Default::default);
            }
            stream
        });
    }

    #[cfg_attr(fast, inline(always))]
    pub fn next<'a>(&'a mut self, slots: Slots, at: At<'a>) -> Gather<'a> {
        let row = self.rows % BLOCK;
        if row == 0 {
            self.grow(slots, at);
        }
        self.rows += 1;
        seen(1);

        let start = self.units.len() - slots.units;
        Gather {
            units: &mut self.units[start..],
            groups: &mut self.groups[..slots.groups],
            texts: &mut self.texts[..slots.texts],
            streams: &mut self.streams[..slots.streams],
            variants: &mut [],
            row,
            at,
            limits: self.limits,
        }
    }

    #[inline(never)]
    pub fn extend<T: Encode>(&mut self, mut values: &[T], at: At<'_>) -> Result<(), PakError> {
        let limits = match const { T::PLACE.is_limited() } {
            true => self.limits,
            false => None,
        };
        while !values.is_empty() {
            let row = self.rows % BLOCK;
            if row == 0 {
                self.grow(T::SLOTS, at);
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
                    row: row + index,
                    at,
                    limits,
                })?;
            }

            self.rows += block.len();
            seen(block.len());
            values = rest;
        }

        Ok(())
    }

    /// Only for numeric rows in an empty table. Always starts a new block.
    #[inline(never)]
    pub fn extend_blocks<T: Encode>(&mut self, values: &[T], at: At<'_>) -> Result<(), PakError> {
        for values in values.chunks(BLOCK) {
            self.grow(T::SLOTS, at);

            let start = self.units.len() - T::SLOTS.units;
            let mut block = Block {
                units: &mut self.units[start..],
                at,
            };
            T::put_block(values.iter(), &mut block)?;
            self.rows += values.len();
            seen(values.len());
        }

        Ok(())
    }

    #[inline(never)]
    pub fn extend_numbers<N: Number>(&mut self, mut values: &[N]) {
        seen(values.len());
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
                self.units.resize(self.units.len() + N::SLOTS.units, [0; 8]);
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

    /// Returns `false` for buffers too large to cache. Skip empty tables because a single large value
    /// can allocate thousands of tables that we'd otherwise clear on every pass.
    #[inline(never)]
    pub fn clear(&mut self) -> bool {
        seen(1);
        if self.rows == 0 {
            return true;
        }

        let mut is_small = self.units.capacity() <= SMALL;
        self.units.clear();
        self.rows = 0;
        for table in self.groups.iter_mut().flatten() {
            is_small &= table.clear();
        }
        for text in &mut self.texts {
            match text {
                Text::Bytes(bytes) => {
                    is_small &= bytes.capacity() <= SMALL * UNIT;
                    bytes.clear();
                }
                Text::Length(length) => *length = 0,
            }
        }
        self.streams.clear();
        is_small
    }

    pub fn flat(&mut self, rows: usize, at: At<'_>) -> Result<&mut Self, PakError> {
        self.rows += rows;
        if self.groups.is_empty() {
            self.groups.push(None);
        }
        table_in(&mut self.groups[0], at.used)
    }
}

#[cfg_attr(fast, inline(always))]
fn table_in<'a>(group: &'a mut Option<Box<Table>>, used: &Used) -> Result<&'a mut Table, PakError> {
    match group {
        Some(table) => Ok(table),
        None => Ok(group.insert(used.add_table()?)),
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
                    row,
                    at: self.at,
                    limits: None,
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
    fn group(&mut self) -> Result<&'a mut Option<Box<Table>>, PakError> {
        self.groups.split_off_first_mut().ok_or_else(misplaced)
    }

    #[cfg_attr(fast, inline(always))]
    fn table(&mut self) -> Result<&'a mut Table, PakError> {
        table_in(self.group()?, self.at.used)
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

impl Limited for Gather<'_> {
    #[cfg_attr(fast, inline(always))]
    fn limits(&mut self) -> &mut Option<&'static Limits> {
        &mut self.limits
    }
}
impl<'a> Sink for Gather<'a> {
    type Outer = Self;

    #[inline]
    fn sized(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        self.at.used.runs_code.set(true);
        let writer = self.streams.split_off_first_mut().ok_or_else(misplaced)?;
        writer.limits = self.limits;

        let start = writer.position();
        put(writer)?;
        let length = writer.position() - start;
        self.at.used.add(&Nested {
            memory: 0,
            longer: mem::take(&mut writer.longer),
        });
        self.length(length)
    }

    #[cfg_attr(fast, inline(always))]
    fn is_secret(&self) -> bool {
        false
    }

    #[cfg_attr(fast, inline(always))]
    fn charge(&mut self, bytes: usize) {
        self.at.used.charge(bytes as u64);
    }

    #[inline]
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        self.at.used.runs_code.set(true);
        let rules = Rules {
            effort: self.at.used.how.effort,
            ..Rules::NONE
        };
        let (result, nested) = foreign(self.at.depth, false, rules, run);
        self.at.used.add(&nested);
        result
    }

    #[inline]
    fn aside<R>(&mut self, run: impl FnOnce() -> R) -> R {
        let (result, nested) = foreign(self.at.depth, false, Rules::NONE, run);
        self.at.used.charge(nested.memory);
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
        let group = variants.get_mut(group).ok_or_else(misplaced)?;
        let table = table_in(group, self.at.used)?;
        let mut inner = table.next(slots, self.at);
        inner.limits = self.limits;

        Ok(mem::replace(self, inner))
    }

    #[cfg_attr(fast, inline(always))]
    fn leave(&mut self, outer: Self) {
        *self = outer;
    }

    #[cfg_attr(fast, inline(always))]
    fn text(&mut self, text: &str, _: usize) -> Result<(), PakError> {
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

        let limits = self.limits.and_then(Limits::row::<T>);
        let group = self.group()?;
        if values.is_empty() {
            return Ok(());
        }
        let table = table_in(group, self.at.used)?;
        table.limits = limits;
        self.at.used.add_rows(values.len());
        T::put_rows(values, table, self.at.deeper::<T>()?).map_err(PakError::in_item::<T>)
    }

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        entries: impl Iterator<Item = E> + Clone,
        _: usize,
    ) -> Result<(), PakError> {
        self.check_max(count, "values")?;
        self.length(count)?;

        let limits = self.limits.and_then(Limits::row::<E::Row>);
        let group = self.group()?;
        if count == 0 {
            return Ok(());
        }
        let table = table_in(group, self.at.used)?;
        table.limits = limits;
        self.at.used.add_rows(count);
        let at = self.at.deeper::<E::Row>()?;
        for entry in entries {
            entry
                .put_row(table, at)
                .map_err(PakError::in_item::<E::Row>)?;
        }
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn boxed<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        let table = self.table()?;
        table.limits = self.limits;
        let at = self.at.deeper::<T>()?;

        value.put_in(&mut table.next(T::SLOTS, at))
    }

    #[cfg_attr(fast, inline(always))]
    fn array<T: Encode, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        if const { T::SLOTS.fits_row(N) } {
            return values.iter().try_for_each(|value| value.put_in(self));
        }

        let table = self.table()?;
        table.limits = self.limits;
        T::put_rows(values, table, self.at)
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
            _ => self.table()?.extend_numbers(bytes),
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
pub fn finish(table: &Table, columns: Columns, writer: &mut Writer) -> Result<usize, PakError> {
    finish_list(table, columns, &[], writer)
}

fn finish_list(
    table: &Table,
    columns: Columns,
    splits: &[Split],
    writer: &mut Writer,
) -> Result<usize, PakError> {
    if table.rows == 0 {
        return Ok(0);
    }

    let stride = table.units.len() / table.rows.div_ceil(BLOCK);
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
        splits,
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
    table: &'a Table,
    writer: &'a mut Writer,
    stride: usize,
    unit: usize,
    group: usize,
    text: usize,
    stream: usize,
    memory: usize,
    error: Option<PakError>,
    splits: &'a [Split],
}
impl<'a> Finish<'a> {
    fn lanes<L: Lane>(&self, unit: usize) -> Blocks<'a, L> {
        let lanes = size_of::<Unit>() / size_of::<L>();
        let units = self.table.units.get(unit..).unwrap_or_default();
        Blocks {
            values: bytemuck::cast_slice(units),
            stride: self.stride * lanes,
            count: self.table.rows,
        }
    }

    fn numbers<L: Lane>(&mut self, kind: Kind) {
        write_numbers(&self.lanes::<L>(self.unit), kind, self.splits, self.writer);
    }

    fn splits_by_variant(
        &self,
        tag: Kind,
        unit: usize,
        variants: usize,
    ) -> Vec<(usize, Vec<Split>)> {
        let mut inside: Vec<(usize, Vec<Split>)> = Vec::new();
        for split in self.splits {
            let by_variant = match tag.bytes {
                1 => by_variant(&self.lanes::<u8>(unit), &split.lists, variants),
                _ => by_variant(&self.lanes::<u32>(unit), &split.lists, variants),
            };
            // Every split visits the same rows, so `by_variant` returns the variants in the same order.
            inside.resize_with(by_variant.len(), Default::default);
            for ((of, splits), (variant, split)) in inside.iter_mut().zip(by_variant) {
                *of = variant;
                splits.push(split);
            }
        }
        inside.sort_unstable_by_key(|&(variant, _)| variant);
        inside
    }

    fn splits_inside(&self, items: &Group) -> Vec<Split> {
        if self.writer.effort < Effort::Alone {
            return Vec::new();
        }

        let counts = self.lanes::<u32>(self.unit - LENGTH.units());
        let is_long = |&count: &u32| count as usize >= items.packs_from;
        if self.splits.is_empty() && !counts.all().any(|counts| counts.iter().any(is_long)) {
            return Vec::new();
        }

        let mut inside: Vec<_> = self
            .splits
            .iter()
            .map(|split| split_inside(&counts, &split.lists, items))
            .collect();

        let all = [OneList {
            rows: self.table.rows,
            packs: false,
            skips: 0,
        }];
        let (lists, first) = match self.splits.last() {
            Some(last) => (&last.lists[..], 1),
            None => (&all[..], 0),
        };
        let most = if items.slots.groups > 0 { SPLITS } else { 1 };
        for skips in first.. {
            if inside.len() >= most || inside.last().is_some_and(|last| !last.packs) {
                break;
            }
            let lists = lists.iter().map(|list| OneList {
                skips: list.skips + skips,
                ..*list
            });
            inside.push(split_inside(&counts, &lists.collect::<Vec<_>>(), items));
        }
        inside
    }

    fn child(&mut self, group: Group, splits: &[Split]) {
        self.group += 1;
        let table = self
            .table
            .groups
            .get(self.group - 1)
            .and_then(Option::as_ref);
        self.writer
            .charge(group.memory(table.map_or(0, |table| table.rows)));
        let Some(table) = table else {
            return;
        };

        match finish_list(table, group.columns, splits, self.writer) {
            Ok(memory) => self.memory = self.memory.saturating_add(memory),
            Err(error) => {
                self.error.get_or_insert(error);
            }
        }
    }
}

fn by_variant<L: Lane>(
    tags: &Blocks<'_, L>,
    lists: &[OneList],
    variants: usize,
) -> Vec<(usize, Split)> {
    seen(lists.len());
    let mut places = Vec::new();
    places.resize(variants, usize::MAX);

    let (mut inside, mut counts, mut found) = (Vec::new(), Vec::new(), Vec::new());
    let mut tags = tags.all().flatten().map(|tag| tag.wide() as usize);
    for list in lists {
        for tag in tags.by_ref().take(list.rows) {
            let Some(place) = places.get_mut(tag) else {
                continue;
            };
            if *place == usize::MAX {
                *place = inside.len();
                inside.push((tag, Split::default()));
                counts.push(0);
            }
            if counts[*place] == 0 {
                found.push(*place);
            }
            counts[*place] += 1;
        }
        for place in found.drain(..) {
            let rows = mem::take(&mut counts[place]);
            inside[place].1.push(OneList { rows, ..*list });
        }
    }
    inside
}

fn split_inside(counts: &Blocks<'_, u32>, lists: &[OneList], items: &Group) -> Split {
    seen(lists.len());
    let mut counts = counts.all().flatten().map(|&count| count as usize);
    let mut inside = Split::default();
    for list in lists {
        let counts = counts.by_ref().take(list.rows);
        if list.packs {
            let rows = counts.sum();
            inside.push(OneList { rows, ..*list });
            continue;
        }

        for rows in counts {
            let is_long = rows >= items.packs_from;
            let packs = is_long && (list.skips == 0 || items.slots.groups == 0);
            inside.push(OneList {
                rows,
                packs,
                skips: list.skips - usize::from(is_long && !packs),
            });
        }
    }
    inside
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
                self.writer.sizes.add(bytes.len());
                self.writer.reserve(bytes.len());
                self.writer.bytes.extend_from_slice(bytes);
            }
            Some(Text::Length(length)) => {
                self.writer.sizes.add(*length);
                self.writer.skipped += length;
            }
            None => (),
        }
        self.text += 1;
    }

    fn stream(&mut self) {
        self.number(LENGTH);
        if let Some(stream) = self.table.streams.get(self.stream) {
            #[cfg(feature = "zeroize")]
            if stream.bytes.is_secret() {
                self.writer.mark_secret();
            }

            self.memory = self.memory.saturating_add(stream.tables);
            self.writer.memory = self.writer.memory.saturating_add(stream.memory);
            self.writer.items += stream.items;
            self.writer.sizes.add(stream.position());
            self.writer.sizes.has_streams = true;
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
        let (tag, unit) = (Kind::tag(count), self.unit);
        self.number(tag);
        let splits = self.splits_by_variant(tag, unit, count);
        for &(variant, slots, columns) in groups {
            let place = splits.binary_search_by_key(&variant, |&(variant, _)| variant);
            let splits = place.map_or(&[][..], |place| &splits[place].1);
            self.child(Group::variant(slots, columns), splits);
        }
    }

    fn list(&mut self, items: Group) {
        self.number(LENGTH);
        if let Some(Some(table)) = self.table.groups.get(self.group)
            && items.counts
        {
            self.writer.items += table.rows as u64;
        }

        let splits = self.splits_inside(&items);
        self.child(items, &splits);
    }

    fn repeat(&mut self, count: usize, items: Group) {
        let splits = self.splits.iter().map(|split| {
            seen(split.lists.len());
            let lists = split.lists.iter().map(|list| OneList {
                rows: list.rows * count,
                ..*list
            });
            Split {
                lists: lists.collect(),
                ..*split
            }
        });
        let splits: Vec<_> = splits.collect();
        self.child(items, &splits);
    }
}
