use super::{
    ARRAY_BYTES, BLOCK, Columns, Group, Kind, LENGTH, Lane, Slots, Unit, Walk, column::Column,
    misplaced, table_memory,
};
use crate::{
    Encode, Failed, Fill, Guard, Limited, Limits, Number, Pak, PakError, Reader, Source, deeper,
    impls, types::Budget,
};
use alloc::{boxed::Box, vec::Vec};
use core::{cell::Cell, mem};
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

pub struct Table<'a> {
    units: Vec<Unit>,
    columns: Vec<Column<'a>>,
    groups: Vec<Option<Box<Self>>>,
    texts: Vec<&'a str>,
    streams: Vec<Reader<'a>>,
    row: usize,
    unread_rows: usize,
    memory: usize,
    pub budget: &'a Budget,
    depth: usize,
    pub limits: Option<&'static Limits>,
}

pub struct Scatter<'t, 'a> {
    units: &'t [Unit],
    groups: &'t mut [Option<Box<Table<'a>>>],
    texts: &'t mut [&'a str],
    streams: &'t mut [Reader<'a>],
    variants: &'t mut [Option<Box<Table<'a>>>],
    row: usize,
    budget: &'a Budget,
    depth: usize,
    limits: Option<&'static Limits>,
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
            unread_rows: 0,
            memory: 0,
            budget,
            depth,
            limits: None,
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
        self.unread_rows = rows;
        if rows == 0 {
            return Ok(());
        }

        let memory = table_memory(slots.units);
        self.budget.charge(memory)?;
        self.memory = memory;
        self.units.reserve_exact(slots.units);

        if rows <= BLOCK {
            self.row = 0;
            self.unread_rows = 0;
        } else {
            // Reserve up to one column per unit because reallocation can copy secrets without wiping the old buffer.
            let columns = if self.budget.in_secret() {
                slots.units
            } else {
                slots.columns.min(slots.units)
            };
            self.columns.reserve_exact(columns);
        }
        self.groups.reserve_exact(slots.groups);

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
            // Padding between fields can contain secrets from the stack.
            self.columns.spare_capacity_mut().zeroize();
        }
    }

    #[inline(never)]
    fn refill(&mut self) -> Result<(), PakError> {
        let rows = self.unread_rows.min(BLOCK);
        if rows == 0 {
            return Err(misplaced());
        }
        self.unread_rows -= rows;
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
            limits: self.limits,
        })
    }

    #[inline(never)]
    pub fn read<T: Pak, F: Fill<T>>(
        &mut self,
        mut count: usize,
        into: &mut F,
    ) -> Result<(), Failed> {
        // Don't run a user's Drop on the placeholder for a failed row.
        let simple = const { F::LIST && T::SLOTS.only_numbers() && !mem::needs_drop::<T>() };
        if simple && T::empty().is_some() {
            return self.read_blocks(count, into);
        }

        let limits = match const { T::PLACE.is_limited() } {
            true => self.limits,
            false => None,
        };
        while count > 0 {
            if self.row == BLOCK {
                self.budget.check(self.refill())?;
            }

            let rows = count.min(BLOCK - self.row);
            let units = &self.units[..T::SLOTS.units];
            let groups = &mut self.groups[..T::SLOTS.groups];
            let texts = &mut self.texts[..T::SLOTS.texts];
            let streams = &mut self.streams[..T::SLOTS.streams];

            for row in self.row..self.row + rows {
                let mut source = Scatter {
                    units,
                    groups,
                    texts,
                    streams,
                    variants: &mut [],
                    row,
                    budget: self.budget,
                    depth: self.depth,
                    limits,
                };
                let added = T::get_with(&mut source, |value| into.add(value))?;
                self.budget.check(added)?;
            }

            self.row += rows;
            count -= rows;
        }
        Ok(())
    }

    #[inline(never)]
    fn read_blocks<T: Pak>(
        &mut self,
        mut count: usize,
        into: &mut impl Fill<T>,
    ) -> Result<(), Failed> {
        while count > 0 {
            if self.row == BLOCK {
                self.budget.check(self.refill())?;
            }

            let rows = count.min(BLOCK - self.row);
            let units = &self.units[..T::SLOTS.units];
            let (budget, depth) = (self.budget, self.depth);
            let first_error = &Cell::new(None);

            let added = into.add_all((self.row..self.row + rows).map(move |row| {
                let mut source = Scatter {
                    units,
                    groups: &mut [],
                    texts: &mut [],
                    streams: &mut [],
                    variants: &mut [],
                    row,
                    budget,
                    depth,
                    limits: None,
                };
                if let Ok(value) = T::get_from(&mut source) {
                    return value;
                }

                let error = budget.error.take();
                first_error.set(first_error.take().or(error));
                loop {
                    if let Some(value) = T::empty() {
                        return value;
                    }
                }
            }));

            if let Some(error) = first_error.take() {
                return Err(budget.fail(error));
            }
            budget.check(added)?;

            self.row += rows;
            count -= rows;
        }
        Ok(())
    }

    fn raw_blocks(&mut self, count: usize) -> Option<&'a [u8]> {
        let rows = count.min(self.unread_rows) / BLOCK * BLOCK;
        let [column] = self.columns.as_mut_slice() else {
            return None;
        };
        let bytes = column.take_raw(rows)?;
        self.unread_rows -= rows;
        Some(bytes)
    }

    #[inline(never)]
    pub fn read_numbers<N: Number>(
        &mut self,
        mut count: usize,
        into: &mut impl Fill<N>,
    ) -> Result<(), Failed> {
        while count > 0 {
            if self.row == BLOCK {
                if N::BYTE
                    && let Some(bytes) = self.raw_blocks(count)
                {
                    let lanes = bytes
                        .iter()
                        .map(|&byte| <N::Lane as Lane>::narrow(byte.into()));
                    let values = lanes.map(|lane| N::of_lane(lane).unwrap_or(N::ZERO));
                    self.budget.check(into.add_all(values))?;
                    count -= bytes.len();
                    continue;
                }
                self.budget.check(self.refill())?;
            }

            let rows = count.min(BLOCK - self.row);
            let lanes = bytemuck::cast_slice::<Unit, N::Lane>(&self.units[..N::SLOTS.units]);
            for &lane in &lanes[self.row..self.row + rows] {
                let value = N::of_lane(lane).ok_or_else(|| self.budget.fail(N::refuse(lane)))?;
                self.budget.check(into.add(value))?;
            }

            self.row += rows;
            count -= rows;
        }
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn array<T: Pak, const N: usize>(&mut self) -> Result<[T; N], Failed> {
        impls::array(self.budget, self.budget.in_secret(), || {
            T::get_from(&mut self.next(T::SLOTS)?)
        })
    }

    pub fn number_array<T: Number, const N: usize>(&mut self) -> Result<[T; N], Failed> {
        let mut values = [T::ZERO; N];
        let mut remaining = values.as_mut_slice();

        while !remaining.is_empty() {
            if self.row == BLOCK {
                self.budget.check(self.refill())?;
            }

            let lanes = bytemuck::cast_slice::<Unit, T::Lane>(&self.units[..T::SLOTS.units]);
            let lanes = &lanes[self.row..];
            let (block, rest) = remaining.split_at_mut(remaining.len().min(lanes.len()));
            for (value, &lane) in block.iter_mut().zip(lanes) {
                *value = T::of_lane(lane).ok_or_else(|| self.budget.fail(T::refuse(lane)))?;
            }

            self.row += block.len();
            remaining = rest;
        }
        Ok(values)
    }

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

    #[inline(never)]
    pub fn close(&mut self) {
        for group in self.groups.iter_mut().flatten() {
            group.close();
        }
        self.budget.refund(mem::take(&mut self.memory));
    }
}
impl Drop for Table<'_> {
    fn drop(&mut self) {
        #[cfg(feature = "zeroize")]
        self.wipe();
        // Keep half charged on failure. A handwritten decoder can retry.
        self.budget.refund(self.memory / 2);
    }
}

impl<'t, 'a> Scatter<'t, 'a> {
    #[cfg_attr(fast, inline(always))]
    fn lane<L: Lane>(&mut self) -> Result<L, Failed> {
        let units = self
            .units
            .split_off(..size_of::<L>())
            .ok_or_else(|| self.budget.fail(misplaced()))?;

        Ok(bytemuck::cast_slice::<Unit, L>(units)[self.row % BLOCK])
    }

    #[cfg_attr(fast, inline(always))]
    fn group(&mut self) -> Result<&'t mut Table<'a>, Failed> {
        self.groups
            .split_off_first_mut()
            .and_then(Option::as_deref_mut)
            .ok_or_else(|| self.budget.fail(misplaced()))
    }

    #[cfg_attr(fast, inline(always))]
    fn list_group<T: Encode>(&mut self) -> Result<Option<(&'t mut Table<'a>, usize)>, Failed> {
        let count = self.length("values")?;
        if count == 0 {
            let _ = self.groups.split_off_first_mut();
            return Ok(None);
        }

        let table = self.group()?;
        table.limits = self.limits.and_then(Limits::row::<T>);
        Ok(Some((table, count)))
    }

    #[cfg_attr(fast, inline(always))]
    fn length(&mut self, unit: &'static str) -> Result<usize, Failed> {
        let length = self.lane::<u32>()? as usize;
        self.check_max(length, unit)?;
        Ok(length)
    }
}
impl Limited for Scatter<'_, '_> {
    #[cfg_attr(fast, inline(always))]
    fn limits(&mut self) -> &mut Option<&'static Limits> {
        &mut self.limits
    }
}
impl<'t, 'a> Source<'a> for Scatter<'t, 'a> {
    type Outer = Self;

    #[cfg_attr(fast, inline(always))]
    fn budget(&self) -> &'a Budget {
        self.budget
    }

    #[inline]
    fn sized(&mut self) -> Result<Reader<'a>, Failed> {
        let length = self.lane::<u32>()? as usize;
        let reader = self
            .streams
            .split_off_first_mut()
            .ok_or_else(|| self.budget.fail(misplaced()))?;

        reader.limits = self.limits;
        self.budget.check(reader.next(length))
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
        let mut inner = table.next(slots)?;
        inner.limits = self.limits;

        Ok(mem::replace(self, inner))
    }

    #[cfg_attr(fast, inline(always))]
    fn leave(&mut self, outer: Self) {
        *self = outer;
    }

    #[cfg_attr(fast, inline(always))]
    fn text(&mut self) -> Result<&'a str, Failed> {
        let length = self.length("bytes")?;

        let text = self
            .texts
            .split_off_first_mut()
            .ok_or_else(|| self.budget.fail(misplaced()))?;

        let Some((value, rest)) = text.split_at_checked(length) else {
            return Err(self.fail(PakError::invalid(
                "string length splits a UTF8 character",
                Some(length as u64),
            )));
        };
        *text = rest;
        Ok(value)
    }

    #[cfg_attr(fast, inline(always))]
    fn list<T: Pak>(&mut self, _: usize, wipe: fn(&mut Vec<T>, bool)) -> Result<Vec<T>, Failed> {
        let Some((table, count)) = self.list_group::<T>()? else {
            return Ok(Vec::new());
        };

        let mut values = Vec::new();
        self.check(Fill::reserve(&mut values, count))?;
        let mut guard = Guard::new(&mut values, wipe, self.budget.in_secret());
        T::get_rows(table, count, &mut *guard)
            .map_err(|failed| self.budget.blame_item::<T>(failed))?;

        guard.disarm();
        Ok(values)
    }

    #[cfg_attr(fast, inline(always))]
    fn fill<T: Pak, F: Fill<T>>(&mut self, into: &mut F, _: usize) -> Result<usize, Failed> {
        let Some((table, count)) = self.list_group::<T>()? else {
            return Ok(0);
        };

        self.check(into.reserve(count))?;
        T::get_rows(table, count, into).map_err(|failed| self.budget.blame_item::<T>(failed))?;
        Ok(count)
    }

    #[cfg_attr(fast, inline(always))]
    fn boxed<T: Pak>(&mut self) -> Result<T, Failed> {
        let table = self.group()?;
        table.limits = self.limits;

        T::get_from(&mut table.next(T::SLOTS)?)
    }

    #[cfg_attr(fast, inline(always))]
    fn array<T: Pak, const N: usize>(&mut self) -> Result<[T; N], Failed> {
        if const { T::SLOTS.fits_row(N) } {
            return impls::array(self.budget, self.budget.in_secret(), || T::get_from(self));
        }

        let table = self.group()?;
        table.limits = self.limits;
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

        *values = self.group()?.number_array()?;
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
        self.reader.budget.charge(group.memory(rows))?;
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
            let length = open.lengths()?;
            let bytes = open.reader.take(length)?;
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

            let mut stack = [0; 16];
            let mut heap = Vec::new();
            let counts = match stack.get_mut(..count) {
                Some(counts) => counts,
                None => {
                    heap.resize(count, 0);
                    heap.as_mut_slice()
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
            if items.counts {
                open.table.budget.count_items(count)?;
            }
            open.child(items, count)
        });
    }

    fn repeat(&mut self, count: usize, items: Group) {
        self.step(|open| open.child(items, open.rows.saturating_mul(count)));
    }
}
