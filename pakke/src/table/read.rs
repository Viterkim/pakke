use super::{
    ARRAY_BYTES, BLOCK, Columns, GROUP_MEMORY, Group, Kind, LENGTH, Lane, Slots, Unit, Walk,
    column::Column, table_memory,
};
use crate::{
    Failed, Fill, Guard, Number, Pak, PakError, Reader, Source, deeper, impls, types::Budget,
};
use alloc::{boxed::Box, vec::Vec};
use core::{cell::Cell, mem};
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

/// Rows on the way in, 64 at a time.
pub struct Table<'a> {
    units: Vec<Unit>,
    columns: Vec<Column<'a>>,
    /// The ones that have rows, an enum has one for every variant.
    groups: Vec<Option<Box<Self>>>,
    texts: Vec<&'a str>,
    streams: Vec<Reader<'a>>,
    /// The next one in `units`.
    row: usize,
    /// Rows that aren't in `units` yet.
    left: usize,
    /// What it charged for itself. The tables in it have their own.
    memory: usize,
    pub budget: &'a Budget,
    /// For a decode call in a conversion.
    depth: usize,
}

/// One row, every field takes its slots off the front.
pub struct Scatter<'t, 'a> {
    units: &'t [Unit],
    groups: &'t mut [Option<Box<Table<'a>>>],
    texts: &'t mut [&'a str],
    streams: &'t mut [Reader<'a>],
    variants: &'t mut [Option<Box<Table<'a>>>],
    row: usize,
    budget: &'a Budget,
    depth: usize,
}

impl<'a> Table<'a> {
    pub fn new(depth: usize, budget: &'a Budget) -> Self {
        Self {
            units: Vec::new(),
            columns: Vec::new(),
            groups: Vec::new(),
            texts: Vec::new(),
            streams: Vec::new(),
            row: BLOCK,
            left: 0,
            memory: 0,
            budget,
            depth,
        }
    }

    #[inline(never)]
    pub fn open(
        &mut self,
        columns: Columns,
        slots: Slots,
        rows: usize,
        reader: &mut Reader<'a>,
    ) -> Result<(), PakError> {
        #[cfg(feature = "zeroize")]
        self.wipe();
        self.units.clear();
        self.columns.clear();
        self.groups.clear();
        self.texts.clear();
        self.streams.clear();
        self.row = BLOCK;
        self.left = rows;
        if rows == 0 {
            return Ok(());
        }

        let memory = table_memory(slots.units);
        self.budget.charge(memory)?;
        self.memory = memory;
        self.units.reserve_exact(slots.units);
        if self.budget.in_secret() {
            // Growing leaves a copy behind, and there's never more columns than units.
            self.columns.reserve_exact(slots.units);
        }
        self.groups.reserve_exact(slots.groups);
        if rows <= BLOCK {
            self.row = 0;
            self.left = 0;
        }

        let mut open = Open {
            reader,
            table: self,
            rows,
            error: None,
        };
        columns(&mut open);
        match open.error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    #[cfg(feature = "zeroize")]
    fn wipe(&mut self) {
        if self.budget.in_secret() {
            self.units.zeroize();
            self.columns.clear();
            // Also gets the bytes between the fields, what was on the stack ends up in there.
            self.columns.spare_capacity_mut().zeroize();
        }
    }

    #[inline(never)]
    fn refill(&mut self) -> Result<(), PakError> {
        let rows = self.left.min(BLOCK);
        if rows == 0 {
            return Err(misplaced());
        }
        self.left -= rows;
        self.row = 0;

        for column in &mut self.columns {
            if !column.done {
                let units = &mut self.units[column.unit..][..column.kind.units()];
                column.block(units, rows)?;
            }
        }
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn next(&mut self, slots: Slots) -> Result<Scatter<'_, 'a>, Failed> {
        if self.row == BLOCK {
            self.budget.check(self.refill())?;
        }

        let row = self.row;
        self.row += 1;
        Ok(Scatter {
            units: &self.units[..slots.units],
            groups: &mut self.groups[..slots.groups],
            texts: &mut self.texts[..slots.texts],
            streams: &mut self.streams[..slots.streams],
            variants: &mut [],
            row,
            budget: self.budget,
            depth: self.depth,
        })
    }

    #[inline(never)]
    pub fn read<T: Pak, F: Fill<T>>(&mut self, count: usize, into: &mut F) -> Result<(), Failed> {
        // Somebody's own Drop shouldn't see the empty ones.
        let simple = const { F::LIST && T::SLOTS.only_numbers() && !mem::needs_drop::<T>() };
        if simple && T::empty().is_some() {
            return self.read_blocks(count, into);
        }

        let mut left = count;

        while left > 0 {
            if self.row == BLOCK {
                self.budget.check(self.refill())?;
            }

            let now = left.min(BLOCK - self.row);
            let units = &self.units[..T::SLOTS.units];
            let groups = &mut self.groups[..T::SLOTS.groups];
            let texts = &mut self.texts[..T::SLOTS.texts];
            let streams = &mut self.streams[..T::SLOTS.streams];

            for row in self.row..self.row + now {
                let mut source = Scatter {
                    units,
                    groups,
                    texts,
                    streams,
                    variants: &mut [],
                    row,
                    budget: self.budget,
                    depth: self.depth,
                };
                let added = T::get_with(&mut source, |value| into.add(value))?;
                self.budget.check(added)?;
            }

            self.row += now;
            left -= now;
        }
        Ok(())
    }

    /// `extend` is quicker than a push for every row, but there's no way to stop it. So a row we refuse
    /// becomes an empty one, and after the block we go back for the error. Without the `move` it loads
    /// everything again for each row and is slower than the push.
    #[inline(never)]
    fn read_blocks<T: Pak>(&mut self, count: usize, into: &mut impl Fill<T>) -> Result<(), Failed> {
        let mut left = count;

        while left > 0 {
            if self.row == BLOCK {
                self.budget.check(self.refill())?;
            }

            let now = left.min(BLOCK - self.row);
            let units = &self.units[..T::SLOTS.units];
            let (budget, depth) = (self.budget, self.depth);
            let get = move |row| {
                T::get_from(&mut Scatter {
                    units,
                    groups: &mut [],
                    texts: &mut [],
                    streams: &mut [],
                    variants: &mut [],
                    row,
                    budget,
                    depth,
                })
            };

            let refused = &Cell::new(false);
            let rows = self.row..self.row + now;
            let added = into.add_all(rows.clone().map(move |row| {
                if let Ok(value) = get(row) {
                    return value;
                }

                refused.set(true);
                loop {
                    if let Some(value) = T::empty() {
                        return value;
                    }
                }
            }));

            if refused.get() {
                for row in rows {
                    get(row)?;
                }
            }
            budget.check(added)?;

            self.row += now;
            left -= now;
        }
        Ok(())
    }

    #[inline(never)]
    pub fn read_numbers<N: Number>(
        &mut self,
        count: usize,
        into: &mut impl Fill<N>,
    ) -> Result<(), Failed> {
        let mut left = count;

        while left > 0 {
            if self.row == BLOCK {
                self.budget.check(self.refill())?;
            }

            let now = left.min(BLOCK - self.row);
            let lanes = bytemuck::cast_slice::<Unit, N::Lane>(&self.units[..N::SLOTS.units]);
            for &lane in &lanes[self.row..self.row + now] {
                let value = N::of_lane(lane).ok_or_else(|| self.budget.fail(N::refuse(lane)))?;
                self.budget.check(into.add(value))?;
            }

            self.row += now;
            left -= now;
        }
        Ok(())
    }

    /// The next `N` rows.
    #[cfg_attr(fast, inline(always))]
    fn array<T: Pak, const N: usize>(&mut self) -> Result<[T; N], Failed> {
        impls::array(self.budget, self.budget.in_secret(), || {
            T::get_from(&mut self.next(T::SLOTS)?)
        })
    }

    /// The next `N` rows when they're a number.
    pub fn some_numbers<T: Number, const N: usize>(&mut self) -> Result<[T; N], Failed> {
        let mut values = [T::ZERO; N];
        let mut left = values.as_mut_slice();

        while !left.is_empty() {
            if self.row == BLOCK {
                self.budget.check(self.refill())?;
            }

            let lanes = bytemuck::cast_slice::<Unit, T::Lane>(&self.units[..T::SLOTS.units]);
            let lanes = &lanes[self.row..];
            let (now, later) = left.split_at_mut(left.len().min(lanes.len()));
            for (value, &lane) in now.iter_mut().zip(lanes) {
                *value = T::of_lane(lane).ok_or_else(|| self.budget.fail(T::refuse(lane)))?;
            }

            self.row += now.len();
            left = later;
        }
        Ok(values)
    }

    /// Lists of arrays keep everything in one column under the rows that count them.
    pub fn read_flat<T: Pak, const N: usize>(
        &mut self,
        count: usize,
        into: &mut impl Fill<[T; N]>,
    ) -> Result<(), Failed> {
        let table = self
            .groups
            .first_mut()
            .and_then(Option::as_deref_mut)
            .ok_or_else(|| self.budget.fail(misplaced()))?;
        for _ in 0..count {
            let value = T::get_some(table)?;
            self.budget.check(into.add(value))?;
        }
        Ok(())
    }

    /// Handwritten types can read less than they wrote. When they didn't, the memory is free again.
    #[inline(never)]
    pub fn close(&mut self) -> Result<(), PakError> {
        for stream in &self.streams {
            stream.end()?;
        }
        for group in self.groups.iter_mut().flatten() {
            group.close()?;
        }

        self.budget.refund(mem::take(&mut self.memory));
        Ok(())
    }
}
impl Drop for Table<'_> {
    fn drop(&mut self) {
        #[cfg(feature = "zeroize")]
        self.wipe();
        // It failed or panicked when there's still some here. A handwritten type can try again then,
        // and so can the ones inside it, so half of it stays to pay for the time that took.
        self.budget.refund(self.memory / 2);
    }
}

#[cold]
fn misplaced() -> PakError {
    PakError::invalid("the type doesn't match its columns", None)
}

impl<'t, 'a> Scatter<'t, 'a> {
    #[cfg_attr(fast, inline(always))]
    fn lane<L: Lane>(&mut self) -> Result<L, Failed> {
        let (mine, rest) = self
            .units
            .split_at_checked(size_of::<L>())
            .ok_or_else(|| self.budget.fail(misplaced()))?;

        self.units = rest;
        Ok(bytemuck::cast_slice::<Unit, L>(mine)[self.row % BLOCK])
    }

    #[cfg_attr(fast, inline(always))]
    fn group(&mut self) -> Result<&'t mut Table<'a>, Failed> {
        match self.skip_group() {
            Some(group) => Ok(group),
            None => Err(self.budget.fail(misplaced())),
        }
    }

    #[cfg_attr(fast, inline(always))]
    fn skip_group(&mut self) -> Option<&'t mut Table<'a>> {
        let groups = mem::take(&mut self.groups);
        let (group, rest) = groups.split_first_mut()?;

        self.groups = rest;
        group.as_deref_mut()
    }
}
impl<'t, 'a> Source<'a> for Scatter<'t, 'a> {
    type Outer = Self;

    #[cfg_attr(fast, inline(always))]
    fn budget(&self) -> &'a Budget {
        self.budget
    }

    #[cfg_attr(fast, inline(always))]
    fn stream(&mut self) -> Result<&mut Reader<'a>, Failed> {
        let streams = mem::take(&mut self.streams);
        let (reader, rest) = streams
            .split_first_mut()
            .ok_or_else(|| self.budget.fail(misplaced()))?;

        self.streams = rest;
        Ok(reader)
    }

    #[cfg_attr(fast, inline(always))]
    fn is_secret(&self) -> bool {
        self.budget.in_secret()
    }

    #[cfg_attr(fast, inline(always))]
    fn charge(&mut self, bytes: usize) -> Result<(), Failed> {
        self.check(self.budget.charge(bytes))
    }

    #[inline]
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        self.budget.foreign(self.depth, false, run)
    }

    #[cfg_attr(fast, inline(always))]
    fn number<N: Number>(&mut self) -> Result<N, Failed> {
        let lane = self.lane()?;
        N::of_lane(lane).ok_or_else(|| self.fail(N::refuse(lane)))
    }

    #[cfg_attr(fast, inline(always))]
    fn wide(&mut self) -> Result<u128, Failed> {
        let low: u64 = self.lane()?;
        let high: u64 = self.lane()?;
        Ok(u128::from(low) | u128::from(high) << 64)
    }

    #[cfg_attr(fast, inline(always))]
    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self) -> Result<usize, Failed> {
        let tag = if const { Kind::tag(VARIANTS).bytes == 1 } {
            usize::from(self.lane::<u8>()?)
        } else {
            self.lane::<u32>()? as usize
        };

        let groups = mem::take(&mut self.groups);
        let (variants, rest) = groups
            .split_at_mut_checked(GROUPS)
            .ok_or_else(|| self.budget.fail(misplaced()))?;
        self.variants = variants;
        self.groups = rest;
        Ok(tag)
    }

    #[cfg_attr(fast, inline(always))]
    fn enter(&mut self, group: usize, slots: Slots) -> Result<Self, Failed> {
        let variants = mem::take(&mut self.variants);
        let table = variants
            .get_mut(group)
            .and_then(Option::as_deref_mut)
            .ok_or_else(|| self.budget.fail(misplaced()))?;
        let inner = table.next(slots)?;

        Ok(mem::replace(self, inner))
    }

    #[cfg_attr(fast, inline(always))]
    fn leave(&mut self, outer: Self) {
        *self = outer;
    }

    #[cfg_attr(fast, inline(always))]
    fn text(&mut self, max: usize) -> Result<&'a str, Failed> {
        let length = self.lane::<u32>()? as usize;
        self.check(self.budget.within(length, max, "bytes"))?;

        let texts = mem::take(&mut self.texts);
        let (text, rest) = texts
            .split_first_mut()
            .ok_or_else(|| self.budget.fail(misplaced()))?;
        self.texts = rest;

        // All of the text got checked in one go, so what's left is lengths that cut a letter in half.
        let Some((mine, later)) = text.split_at_checked(length) else {
            return Err(self.fail(PakError::invalid(
                "a text this long ends in the middle of a letter",
                Some(length as u64),
            )));
        };
        *text = later;
        Ok(mine)
    }

    #[cfg_attr(fast, inline(always))]
    fn list<T: Pak>(
        &mut self,
        max: usize,
        _: usize,
        wipe: fn(&mut Vec<T>, bool),
    ) -> Result<Vec<T>, Failed> {
        let count = self.lane::<u32>()? as usize;
        self.check(self.budget.within(count, max, "values"))?;

        if count == 0 {
            self.skip_group();
            return Ok(Vec::new());
        }

        let table = self.group()?;
        let mut values = Vec::new();
        self.check(Fill::reserve(&mut values, count))?;
        let mut guard = Guard::new(&mut values, wipe, self.budget.in_secret());
        T::get_rows(table, count, &mut *guard)?;

        guard.disarm();
        Ok(values)
    }

    #[cfg_attr(fast, inline(always))]
    fn fill<T: Pak>(
        &mut self,
        into: &mut impl Fill<T>,
        max: usize,
        _: usize,
    ) -> Result<usize, Failed> {
        let count = self.lane::<u32>()? as usize;
        self.check(self.budget.within(count, max, "values"))?;

        if count == 0 {
            self.skip_group();
            return Ok(0);
        }

        let table = self.group()?;
        self.check(into.reserve(count))?;
        T::get_rows(table, count, into)?;
        Ok(count)
    }

    #[cfg_attr(fast, inline(always))]
    fn boxed<T: Pak>(&mut self) -> Result<T, Failed> {
        let table = self.group()?;

        T::get_from(&mut table.next(T::SLOTS)?)
    }

    #[cfg_attr(fast, inline(always))]
    fn array<T: Pak, const N: usize>(&mut self) -> Result<[T; N], Failed> {
        if const { T::SLOTS.fits_row(N) } {
            return impls::array(self.budget, self.budget.in_secret(), || T::get_from(self));
        }

        let table = self.group()?;
        if const { T::FLAT } {
            return T::get_some(table);
        }
        table.array()
    }

    #[cfg_attr(fast, inline(always))]
    fn numbers<T: Number, const N: usize>(&mut self, values: &mut [T; N]) -> Result<(), Failed> {
        if const { T::SLOTS.fits_row(N) } {
            for value in values {
                *value = self.number()?;
            }
            return Ok(());
        }

        *values = self.group()?.some_numbers()?;
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], Failed> {
        let mut bytes = [0; N];
        match N {
            0..=4 => {
                for byte in &mut bytes {
                    *byte = self.lane()?;
                }
            }
            5..=ARRAY_BYTES => {
                let (words, last) = bytes.as_chunks_mut();
                for word in words {
                    *word = self.lane::<u64>()?.to_le_bytes();
                }

                if !last.is_empty() {
                    let word = self.lane::<u64>()?.to_le_bytes();
                    last.copy_from_slice(&word[..last.len()]);
                }
            }
            _ => self.numbers(&mut bytes)?,
        }
        Ok(bytes)
    }
}

struct Open<'r, 'a> {
    reader: &'r mut Reader<'a>,
    table: &'r mut Table<'a>,
    rows: usize,
    error: Option<PakError>,
}
impl<'a> Open<'_, 'a> {
    /// Up to 64 rows are read right here, more than that wait for their turn.
    fn column(&mut self, kind: Kind) -> Result<(), PakError> {
        let unit = self.table.units.len();
        self.table.units.resize(unit + kind.units(), [0; 8]);

        let mut column = Column::new(kind, unit);
        column.open(self.reader, self.rows)?;
        if self.rows <= BLOCK {
            return column.block(&mut self.table.units[unit..], self.rows);
        }

        self.table.columns.push(column);
        Ok(())
    }

    /// How many items or bytes the rows have together.
    fn lengths(&mut self) -> Result<usize, PakError> {
        self.column(LENGTH)?;
        if let Some(column) = self.table.columns.last() {
            return column.sum(self.rows);
        }

        let unit = self.table.units.len() - LENGTH.units();
        let lengths = bytemuck::cast_slice::<Unit, u32>(&self.table.units[unit..]);
        let sum = lengths.iter().map(|&length| u64::from(length)).sum();
        super::length(sum)
    }

    /// How many rows have each tag.
    fn tags(&self, kind: Kind, counts: &mut [usize]) -> Result<(), PakError> {
        if let Some(column) = self.table.columns.last() {
            return column.count(self.rows, counts);
        }

        let units = &self.table.units[self.table.units.len() - kind.units()..];
        for row in 0..self.rows {
            let tag = match kind.bytes {
                1 => usize::from(bytemuck::cast_slice::<Unit, u8>(units)[row]),
                _ => bytemuck::cast_slice::<Unit, u32>(units)[row] as usize,
            };
            if let Some(count) = counts.get_mut(tag) {
                *count += 1;
            }
        }
        Ok(())
    }

    fn child(&mut self, group: Group, rows: usize) -> Result<(), PakError> {
        let memory = group.item.saturating_mul(rows);
        self.reader
            .budget
            .charge(memory.saturating_add(GROUP_MEMORY))?;
        if rows == 0 {
            self.table.groups.push(None);
            return Ok(());
        }

        let depth = deeper(self.table.depth, group.levels)?;
        let mut table = Box::new(Table::new(depth, self.table.budget));
        table.open(group.columns, group.slots, rows, self.reader)?;
        self.table.groups.push(Some(table));
        Ok(())
    }

    fn step(&mut self, step: impl FnOnce(&mut Self) -> Result<(), PakError>) {
        if self.error.is_none()
            && let Err(error) = step(self)
        {
            self.error = Some(error);
        }
    }
}
impl Walk for Open<'_, '_> {
    fn fields(&mut self, ty: &'static str, fields: &[(&'static str, Columns)]) {
        for &(name, columns) in fields {
            if self.error.is_some() {
                return;
            }

            columns(self);
            if let Some(error) = self.error.take() {
                self.error = Some(error.in_field(ty, name));
            }
        }
    }

    fn number(&mut self, kind: Kind) {
        self.step(|open| open.column(kind));
    }

    fn text(&mut self) {
        self.step(|open| {
            let length = open.lengths()?;
            let bytes = open.reader.take(length)?;

            open.table.texts.push(core::str::from_utf8(bytes)?);
            Ok(())
        });
    }

    fn stream(&mut self) {
        self.step(|open| {
            let bytes = open.reader.slice()?;
            let stream = open.reader.inside(bytes, open.table.depth);

            open.table.streams.push(stream);
            Ok(())
        });
    }

    fn variants(&mut self, count: usize, groups: &[(usize, Slots, Columns)]) {
        self.step(|open| {
            let kind = Kind::tag(count);
            open.column(kind)?;
            if groups.is_empty() {
                return Ok(());
            }

            let mut few = [0; 16];
            let mut many = Vec::new();
            let counts = match few.get_mut(..count) {
                Some(counts) => counts,
                None => {
                    many.resize(count, 0);
                    many.as_mut_slice()
                }
            };
            open.tags(kind, counts)?;
            for &(tag, slots, columns) in groups {
                let rows = counts.get(tag).copied().unwrap_or(0);
                open.child(Group::variant(slots, columns), rows)?;
            }
            Ok(())
        });
    }

    fn list(&mut self, items: Group) {
        self.step(|open| {
            let count = open.lengths()?;
            open.child(items, count)
        });
    }

    fn repeat(&mut self, count: usize, items: Group) {
        self.step(|open| open.child(items, open.rows.saturating_mul(count)));
    }
}
