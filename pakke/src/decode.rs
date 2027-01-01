use super::{
    CALL_MEMORY, Encode, Failed, Fill, Guard, ITEMS, Limited, Limits, MessageMax, Number, PADDING,
    Pak, PakError, PakReason, Reader, Slots, Source, deeper, levels,
    limits::part_of_rows,
    memory_budget, own_levels, slot,
    table::{
        BLOCK, Columns,
        column::{fill_numbers, number_arrays, numbers},
        read::Table,
    },
    types::Budget,
};
#[cfg(feature = "zeroize")]
use crate::SentBytes;
use alloc::{boxed::Box, string::String, vec::Vec};
#[cfg(feature = "zeroize")]
use core::mem;
use core::{any::type_name, cell::Cell, mem::ManuallyDrop, ops::Range};

/// Reads one message from [`encode`](crate::encode()). Field names and types aren't in the bytes,
/// so swapping two `u32` fields silently swaps their values. For files use [`save`](crate::save())
/// and [`load`](crate::load()).
///
/// # Limits
///
/// A few bytes can represent millions of items. Put `#[pak(max_len = 4096, max_items = 100)]` on
/// the message type to limit its size and item count. Pakke budgets 16 MiB plus 512 bytes per
/// input byte for decoding. A `Box` or map can still abort on a full heap.
///
/// Don't decode untrusted recursive data on a small chip. You can run out of stack before 128 levels.
#[track_caller]
pub fn decode<T: Pak>(bytes: &[u8]) -> Result<T, (PakError, String)> {
    match Budget::with(|budget| budget.decode(bytes, memory_budget(bytes.len()))) {
        Ok(value) => Ok(value),
        Err(error) => Err(error.reported("decode", type_name::<T>())),
    }
}

#[inline]
pub fn decode_derived<T: Pak>(reader: &mut Reader<'_>) -> Result<T, PakError> {
    T::get_from(reader).map_err(|failed| reader.why(failed))
}

const IDLE: u64 = u64::MAX;

pub struct Restore<'a> {
    budget: &'a Budget,
    outer: Option<Box<Outer>>,
}
struct Outer {
    remaining: u64,
    limit: u64,
    depth: usize,
    items: u64,
    max_items: u64,
    trusted: bool,
    error: Option<PakError>,
}
impl Drop for Restore<'_> {
    #[inline]
    fn drop(&mut self) {
        match self.outer.take() {
            Some(outer) => self.budget.restore(*outer),
            None => self.budget.remaining.set(IDLE),
        }
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::idle()
    }
}
impl Budget {
    const fn idle() -> Self {
        Self {
            remaining: Cell::new(IDLE),
            limit: Cell::new(0),
            depth: Cell::new(0),
            items: Cell::new(u64::MAX),
            max_items: Cell::new(u64::MAX),
            secret: Cell::new(false),
            trusted: Cell::new(false),
            trust_next: Cell::new(false),
            #[cfg(feature = "zeroize")]
            watched: Cell::new(false),
            #[cfg(feature = "zeroize")]
            secrets: ManuallyDrop::new(Cell::new(Vec::new())),
            error: ManuallyDrop::new(Cell::new(None)),
        }
    }

    #[cfg(feature = "std")]
    #[inline]
    pub fn with<R>(run: impl FnOnce(&Self) -> R) -> R {
        std::thread_local! {
            static BUDGET: Budget = const { Budget::idle() };
        }
        BUDGET.with(run)
    }

    #[cfg(not(feature = "std"))]
    #[inline]
    pub fn with<R>(run: impl FnOnce(&Self) -> R) -> R {
        run(&Self::idle())
    }

    pub fn is_outermost(&self) -> bool {
        self.remaining.get() == IDLE
    }

    #[inline]
    pub fn start(&self, limit: u64, levels: usize) -> Result<Restore<'_>, PakError> {
        let limit = limit.min(IDLE - 1);
        if !self.is_outermost() {
            return self.start_nested(limit, levels);
        }

        self.remaining.set(limit);
        self.limit.set(limit);
        Ok(Restore {
            budget: self,
            outer: None,
        })
    }

    #[cold]
    #[inline(never)]
    fn start_nested(&self, limit: u64, levels: usize) -> Result<Restore<'_>, PakError> {
        let outer = Outer {
            remaining: self.remaining.get(),
            limit: self.limit.get(),
            depth: self.depth.get(),
            items: self.items.replace(u64::MAX),
            max_items: self.max_items.replace(u64::MAX),
            trusted: self.trusted.replace(self.trust_next.replace(false)),
            error: self.error.take(),
        };

        let (limit, depth) = (limit.min(outer.remaining), outer.depth);
        let restore = Restore {
            budget: self,
            outer: Some(Box::new(outer)),
        };
        self.remaining.set(limit);
        self.limit.set(limit);
        self.depth.set(deeper(depth, levels)?);
        Ok(restore)
    }

    #[cold]
    #[inline(never)]
    fn restore(&self, outer: Outer) {
        let remaining = outer.remaining - self.limit.get() + self.remaining.get();
        self.remaining.set(remaining);
        self.limit.set(outer.limit);
        self.depth.set(outer.depth);
        self.items.set(outer.items);
        self.max_items.set(outer.max_items);
        self.trusted.set(outer.trusted);

        if outer.error.is_some() {
            self.error.set(outer.error);
        }
    }

    #[inline]
    pub fn decode<T: Pak>(&self, bytes: &[u8], limit: u64) -> Result<T, PakError> {
        let _restore = self.start(limit, const { own_levels::<T>() })?;
        self.limited(bytes.len(), T::message_max_in(bytes), || {
            self.read_all(bytes)
        })
    }

    #[inline]
    pub fn limited<R>(
        &self,
        length: usize,
        max: MessageMax,
        read: impl FnOnce() -> Result<R, PakError>,
    ) -> Result<R, PakError> {
        struct ResetItems<'a>(&'a Budget);
        impl Drop for ResetItems<'_> {
            fn drop(&mut self) {
                self.0.items.set(u64::MAX);
                self.0.max_items.set(u64::MAX);
            }
        }

        self.whole(length, max.bytes)?;

        // Calling `read` in both branches makes the reader spill out of registers.
        let _reset = (max.items < usize::MAX).then(|| {
            self.items.set(max.items as u64);
            self.max_items.set(max.items as u64);
            ResetItems(self)
        });
        read()
    }

    pub fn decode_converted<T: Pak>(&self, bytes: &[u8], limit: u64) -> Result<T, PakError> {
        let _restore = self.start(limit, const { own_levels::<T>() })?;
        self.limited(0, T::message_max_in(bytes), || self.read_all(bytes))
    }

    #[inline]
    fn read_all<T: Pak>(&self, bytes: &[u8]) -> Result<T, PakError> {
        let mut reader = Reader {
            rest: bytes,
            total: bytes.len(),
            budget: self,
            depth: self.depth.get(),
            secret: self.secret.get(),
            limits: None,
        };

        let mut value = match T::get_from(&mut reader) {
            Ok(value) => value,
            Err(failed) => {
                #[cfg(feature = "zeroize")]
                self.record_secret(bytes);
                return Err(self.why(failed));
            }
        };
        if !reader.rest.is_empty()
            && let Err(error) = self.padding(&reader)
        {
            #[cfg(feature = "zeroize")]
            self.record_secret(bytes);
            value.wipe(self.in_secret());
            return Err(error);
        }
        Ok(value)
    }

    #[cold]
    #[inline(never)]
    pub fn padding(&self, reader: &Reader<'_>) -> Result<(), PakError> {
        match reader.rest.strip_prefix(PADDING) {
            Some(zeros) if zeros.iter().all(|&byte| byte == 0) => Ok(()),
            Some(_) | None => reader.end(),
        }
    }

    #[inline]
    pub fn charge(&self, bytes: usize) -> Result<(), PakError> {
        let Some(remaining) = self.remaining.get().checked_sub(bytes as u64) else {
            let max = usize::try_from(self.limit.get()).unwrap_or(usize::MAX);
            return Err(PakReason::TooMuchMemory { max }.into());
        };

        self.remaining.set(remaining);
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    pub fn within(&self, count: usize, max: usize, unit: &'static str) -> Result<(), PakError> {
        if count > max {
            return self.over(count, max, unit);
        }
        Ok(())
    }

    #[cold]
    fn over(&self, count: usize, max: usize, unit: &'static str) -> Result<(), PakError> {
        match self.trusted.get() {
            true => Ok(()),
            false => super::within(count, max, unit),
        }
    }

    #[inline]
    pub fn whole(&self, bytes: usize, max: usize) -> Result<(), PakError> {
        if bytes > max && !self.trusted.get() {
            return Err(PakReason::MessageTooLong { max }.into());
        }
        Ok(())
    }

    #[inline]
    pub fn count_items(&self, count: usize) -> Result<(), PakError> {
        match self.items.get().checked_sub(count as u64) {
            Some(remaining) => {
                self.items.set(remaining);
                Ok(())
            }
            None => self.too_many(count),
        }
    }

    #[cold]
    fn too_many(&self, count: usize) -> Result<(), PakError> {
        let max = self.max_items.get();
        let count = (max - self.items.get()).saturating_add(count as u64);
        let [count, max] = [count, max].map(|many| usize::try_from(many).unwrap_or(usize::MAX));
        self.over(count, max, ITEMS)
    }

    pub fn refund(&self, bytes: usize) {
        self.remaining.set(self.remaining.get() + bytes as u64);
    }

    #[cfg_attr(fast, inline(always))]
    pub fn check<T>(&self, result: Result<T, PakError>) -> Result<T, Failed> {
        result.map_err(|error| self.fail(error))
    }

    #[cold]
    pub fn fail(&self, error: PakError) -> Failed {
        self.error.set(Some(error));
        Failed
    }

    #[cold]
    pub fn blame(&self, ty: &'static str, field: &'static str) -> Failed {
        self.fail(self.why(Failed).in_field(ty, field))
    }

    #[cold]
    pub fn blame_item<Row: Encode>(&self, failed: Failed) -> Failed {
        self.fail(self.why(failed).in_item::<Row>())
    }

    #[cold]
    pub fn why(&self, _: Failed) -> PakError {
        let error = self.error.take();
        error.unwrap_or_else(|| PakError::invalid("decoder failed without recording an error", None))
    }

    #[cfg_attr(fast, inline(always))]
    pub fn in_secret(&self) -> bool {
        cfg!(feature = "zeroize") && self.secret.get()
    }

    #[cfg(feature = "zeroize")]
    pub fn watch<R>(&self, read: impl FnOnce() -> R) -> (R, Vec<Range<usize>>) {
        struct RestoreSecrets<'a> {
            budget: &'a Budget,
            watched: bool,
            before: Vec<Range<usize>>,
        }
        impl Drop for RestoreSecrets<'_> {
            fn drop(&mut self) {
                let found = self.budget.secrets.take();
                if self.watched {
                    self.before.extend(found);
                }
                self.budget.watched.set(self.watched);
                self.budget.secrets.set(mem::take(&mut self.before));
            }
        }

        let mut restore = RestoreSecrets {
            budget: self,
            watched: self.watched.replace(true),
            before: self.secrets.take(),
        };
        let result = read();

        let secrets = self.secrets.take();
        if restore.watched {
            restore.before.extend_from_slice(&secrets);
        }
        (result, secrets)
    }

    #[cfg(not(feature = "zeroize"))]
    pub fn watch<R>(&self, read: impl FnOnce() -> R) -> (R, Vec<Range<usize>>) {
        (read(), Vec::new())
    }

    // An older version or unread fields can put the secret anywhere in the message.
    #[cfg(feature = "zeroize")]
    pub fn record_secret(&self, bytes: &[u8]) {
        if self.watched.get() {
            let start = bytes.as_ptr() as usize;
            let mut secrets = self.secrets.take();
            secrets.push(start..start + bytes.len());
            self.secrets.set(secrets);
        }
    }

    #[inline]
    pub fn foreign<R>(&self, depth: usize, secret: bool, run: impl FnOnce() -> R) -> R {
        struct RestoreDepth<'a> {
            budget: &'a Budget,
            depth: usize,
            secret: bool,
        }
        impl Drop for RestoreDepth<'_> {
            fn drop(&mut self) {
                self.budget.depth.set(self.depth);
                self.budget.secret.set(self.secret);
            }
        }

        let restore = RestoreDepth {
            budget: self,
            depth: self.depth.replace(depth),
            secret: self.secret.get(),
        };
        self.secret.set(secret || restore.secret);
        run()
    }
}

impl<'a> Reader<'a> {
    #[doc(hidden)]
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// Bytes read so far. The count can restart at 0 in a packed list because each column has its own reader.
    pub fn position(&self) -> usize {
        self.total - self.rest.len()
    }

    pub(super) fn inside(&self, bytes: &'a [u8], depth: usize) -> Self {
        Self {
            rest: bytes,
            total: bytes.len(),
            depth,
            ..*self
        }
    }

    #[inline]
    pub(super) fn end(&self) -> Result<(), PakError> {
        if self.rest.is_empty() {
            return Ok(());
        }

        Err(PakError::invalid(
            "extra bytes after the value",
            Some(self.rest.len() as u64),
        ))
    }

    #[doc(hidden)]
    pub fn why(&self, failed: Failed) -> PakError {
        self.budget.why(failed)
    }

    #[inline]
    pub(super) fn custom<T: Pak>(mut self) -> Result<T, Failed> {
        self.charge(T::MEMORY.max(CALL_MEMORY))?;
        #[cfg(feature = "zeroize")]
        if const { <T::Bytes as SentBytes>::SECRET } {
            self.budget.record_secret(self.rest);
        }
        let mut value = self.deeper::<T, _>(|reader| {
            let budget = reader.budget;
            let (depth, secret) = (reader.depth, reader.secret);
            budget.check(budget.foreign(depth, secret, || T::decode_data(reader)))
        })?;

        if let Err(error) = self.end() {
            value.wipe(true);
            return Err(self.fail(error));
        }
        Ok(value)
    }

    #[inline]
    pub(super) fn next(&mut self, length: usize) -> Result<Self, PakError> {
        let start = self.position();
        let Some(bytes) = self.rest.split_off(..length) else {
            #[cfg(feature = "zeroize")]
            self.budget.record_secret(self.rest);
            return Err(truncated());
        };

        Ok(Self {
            rest: bytes,
            total: start + length,
            ..*self
        })
    }

    #[inline]
    pub(super) fn rows<Row: Pak, R>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<R, Failed>,
    ) -> Result<R, Failed> {
        part_of_rows!(Row, self, self.deeper::<Row, _>(read))
            .map_err(|failed| self.budget.blame_item::<Row>(failed))
    }

    #[inline]
    pub(super) fn deeper<T: Pak, R>(
        &mut self,
        get: impl FnOnce(&mut Self) -> Result<R, Failed>,
    ) -> Result<R, Failed> {
        let outer = self.depth;
        self.depth = self.check(deeper(outer, const { levels::<T>() }))?;
        let result = get(self);

        self.depth = outer;
        result
    }

    #[inline]
    pub(super) fn count(&mut self) -> Result<(usize, bool), Failed> {
        let header = self.budget.check(self.unsigned())?;
        let count = self.check(length(header / 2))?;
        self.check_max(count, "values")?;

        Ok((count, header % 2 == 1))
    }

    #[inline]
    pub(super) fn read_list<T: Pak>(
        &mut self,
        count: usize,
        packed: bool,
        wipe: fn(&mut Vec<T>, bool),
    ) -> Result<Vec<T>, Failed> {
        let mut values = Vec::new();
        let mut guard = Guard::new(&mut values, wipe, self.secret);
        self.fill_rows(count, packed, &mut *guard)?;

        guard.disarm();
        Ok(values)
    }

    fn fill_rows<T: Pak, F: Fill<T>>(
        &mut self,
        count: usize,
        packed: bool,
        into: &mut F,
    ) -> Result<(), Failed> {
        if packed {
            return self.table_rows(count, into);
        }

        self.check(into.reserve(count))?;
        if const { F::LIST } {
            return T::get_plain(self, count, into);
        }

        for _ in 0..count {
            let value = T::get_from(self)?;
            self.check(into.add(value))?;
        }
        Ok(())
    }

    fn table_rows<T: Pak>(&mut self, count: usize, into: &mut impl Fill<T>) -> Result<(), Failed> {
        self.tables(
            T::items,
            T::ITEMS,
            T::CHUNK,
            count,
            &mut |budget, table, rows| {
                if rows == 0 {
                    return budget.check(into.reserve(count));
                }
                T::get_rows(table, rows, into)
            },
        )
    }

    fn tables(
        &mut self,
        columns: Columns,
        slots: Slots,
        chunk: usize,
        count: usize,
        read: &mut dyn FnMut(&Budget, &mut Table<'a>, usize) -> Result<(), Failed>,
    ) -> Result<(), Failed> {
        self.check(self.check_table(count))?;
        let mut table = Table::new(self.depth, self.budget);
        table.limits = self.limits;
        let mut remaining = count;

        while remaining > 0 {
            let rows = remaining.min(chunk);
            self.budget.check(table.open(columns, slots, rows, self))?;

            if remaining == count {
                read(self.budget, &mut table, 0)?;
            }
            remaining -= rows;
            read(self.budget, &mut table, rows)?;
            table.close();
        }
        Ok(())
    }

    pub(super) fn number_rows<N: Number>(
        &mut self,
        count: usize,
        packed: bool,
    ) -> Result<Vec<N>, Failed> {
        if packed {
            self.check(self.check_table(count))?;
            return self.budget.check(numbers(self, count));
        }
        if count >= BLOCK {
            if let Some(values) = self.raw_rows::<N, 1, 1>(count, false) {
                return Ok(values.into_flattened().into_flattened());
            }
            if let Some(values) = self.bit_rows(count) {
                return Ok(values);
            }
        }
        self.plain_numbers(count, N::ZERO, N::read_all)
    }

    pub(super) fn fill_numbers<N: Number>(
        &mut self,
        values: &mut [N],
        packed: bool,
    ) -> Result<(), Failed> {
        if packed {
            self.check(self.check_table(values.len()))?;
            return self.budget.check(fill_numbers(self, values));
        }
        N::read_all(self, values)
    }

    pub(super) fn raw_rows<T: Number, const N: usize, const M: usize>(
        &mut self,
        count: usize,
        packed: bool,
    ) -> Option<Vec<[[T; N]; M]>> {
        if count == 0 || self.secret {
            return None;
        }
        let rest = match packed {
            true => self.rest.strip_prefix(&[T::RAW])?,
            false if T::KIND.is_float || T::KIND.bytes == 1 => self.rest,
            false => return None,
        };

        let size = size_of::<[[T; N]; M]>().checked_mul(count)?;
        let (bytes, rest) = rest.split_at_checked(size)?;
        let values = T::of_rows(bytes)?;
        self.rest = rest;
        Some(values)
    }

    fn bit_rows<N: Number>(&mut self, count: usize) -> Option<Vec<N>> {
        if self.secret {
            return None;
        }
        let (bytes, rest) = self.rest.split_at_checked(count.div_ceil(8))?;
        let last = bytes.last()?;
        if !count.is_multiple_of(8) && last >> (count % 8) != 0 {
            return None;
        }

        let mut values = N::of_bits(bytes)?;
        values.truncate(count);
        self.rest = rest;
        Some(values)
    }

    pub(super) fn array_rows<N: Number, const M: usize>(
        &mut self,
        count: usize,
        packed: bool,
    ) -> Result<Vec<[N; M]>, Failed> {
        if let Some(values) = self.raw_rows::<N, M, 1>(count, packed) {
            return Ok(values.into_flattened());
        }
        if packed {
            self.check(self.check_table(count))?;
            return self.budget.check(number_arrays(self, count));
        }
        self.plain_numbers(count, [N::ZERO; M], |reader, values| {
            N::read_all(reader, values.as_flattened_mut())
        })
    }

    #[cfg_attr(fast, inline(always))]
    fn plain_numbers<T: Pak + Copy>(
        &mut self,
        count: usize,
        zero: T,
        read: impl FnOnce(&mut Self, &mut [T]) -> Result<(), Failed>,
    ) -> Result<Vec<T>, Failed> {
        let mut values = Vec::new();
        self.check(Fill::reserve(&mut values, count))?;
        values.resize(count, zero);

        let mut guard = Guard::new(&mut values, Encode::wipe, self.secret);
        read(self, &mut guard)?;
        guard.disarm();
        Ok(values)
    }

    // A table would keep a copy of the secret.
    pub(super) fn check_table(&self, count: usize) -> Result<(), PakError> {
        // A handwritten type can embed a packed message from before it was marked secret.
        let secret = self.secret && !self.budget.secret.get();
        if count == 0 || secret {
            return Err(PakError::invalid("invalid column encoding for an empty list or a secret", None));
        }
        Ok(())
    }

    /// Reads a nested value, counting it against the depth and memory limits.
    #[inline]
    pub fn read<T: Pak>(&mut self) -> Result<T, PakError> {
        self.budget.charge(const { slot::<T>() })?;
        // After a caught panic `self.depth` can still include the failed read.
        let outer = self.budget.depth.get();
        self.depth = deeper(outer, const { own_levels::<T>().saturating_sub(1) })?;
        let value = T::get_from(self);

        self.depth = outer;
        value.map_err(|failed| self.budget.why(failed))
    }

    #[inline]
    pub fn byte(&mut self) -> Result<u8, PakError> {
        self.rest.split_off_first().copied().ok_or_else(truncated)
    }

    /// Reads the next `count` bytes without copying them.
    #[inline]
    pub fn take(&mut self, count: usize) -> Result<&'a [u8], PakError> {
        self.rest.split_off(..count).ok_or_else(truncated)
    }

    #[inline]
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], PakError> {
        let (taken, rest) = self.rest.split_first_chunk().ok_or_else(truncated)?;

        self.rest = rest;
        Ok(*taken)
    }

    /// Reads a length written with [`Writer::length`](crate::Writer::length).
    #[inline]
    pub fn length(&mut self) -> Result<usize, PakError> {
        length(self.unsigned()?)
    }

    /// Reads unsigned LEB128 from [`Writer::unsigned`](crate::Writer::unsigned).
    #[inline]
    pub fn unsigned(&mut self) -> Result<u64, PakError> {
        read_varint(&mut self.rest)
    }

    /// Reads zigzag LEB128 from [`Writer::signed`](crate::Writer::signed).
    #[inline]
    pub fn signed(&mut self) -> Result<i64, PakError> {
        let value = self.unsigned()?;

        Ok((value >> 1) as i64 ^ -((value & 1) as i64))
    }

    /// Reads unsigned LEB128 from [`Writer::unsigned_wide`](crate::Writer::unsigned_wide).
    pub fn unsigned_wide(&mut self) -> Result<u128, PakError> {
        let mut value = 0;

        for shift in (0..128).step_by(7) {
            let byte = self.byte()?;

            if shift == 126 && byte > 3 {
                break;
            }

            value |= u128::from(byte & 0x7f) << shift;

            if byte < 0x80 {
                if byte == 0 && shift != 0 {
                    break;
                }
                return Ok(value);
            }
        }

        Err(PakError::invalid("invalid LEB128 number", None))
    }

    /// Reads zigzag LEB128 from [`Writer::signed_wide`](crate::Writer::signed_wide).
    pub fn signed_wide(&mut self) -> Result<i128, PakError> {
        let value = self.unsigned_wide()?;

        Ok((value >> 1) as i128 ^ -((value & 1) as i128))
    }

    /// Reads the length and borrows the bytes written with [`Writer::slice`](crate::Writer::slice).
    #[inline]
    pub fn slice(&mut self) -> Result<&'a [u8], PakError> {
        let length = self.length()?;

        self.take(length)
    }
}
impl Limited for Reader<'_> {
    #[cfg_attr(fast, inline(always))]
    fn limits(&mut self) -> &mut Option<&'static Limits> {
        &mut self.limits
    }
}
impl<'a> Source<'a> for Reader<'a> {
    type Outer = ();

    #[cfg_attr(fast, inline(always))]
    fn budget(&self) -> &'a Budget {
        self.budget
    }

    #[inline]
    fn sized(&mut self) -> Result<Reader<'a>, Failed> {
        let length = self.budget.check(self.length())?;
        self.budget.check(self.next(length))
    }

    fn plain(&mut self) -> Option<&mut Reader<'a>> {
        Some(self)
    }

    #[cfg_attr(fast, inline(always))]
    fn is_secret(&self) -> bool {
        self.secret
    }

    #[cfg_attr(fast, inline(always))]
    fn charge(&mut self, bytes: usize) -> Result<(), Failed> {
        self.check(self.budget.charge(bytes))
    }

    #[inline]
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        self.budget.foreign(self.depth, self.secret, run)
    }

    #[cfg_attr(fast, inline(always))]
    fn number<N: Number>(&mut self) -> Result<N, Failed> {
        N::read(self)
    }

    #[cfg_attr(fast, inline(always))]
    fn wide(&mut self) -> Result<u128, Failed> {
        self.budget.check(self.unsigned_wide())
    }

    #[cfg_attr(fast, inline(always))]
    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self) -> Result<usize, Failed> {
        if const { VARIANTS <= 128 } {
            return self.budget.check(self.byte()).map(usize::from);
        }

        self.budget.check(self.length())
    }

    #[cfg_attr(fast, inline(always))]
    fn enter(&mut self, _: usize, _: Slots) -> Result<(), Failed> {
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn leave(&mut self, (): ()) {}

    #[inline]
    fn text(&mut self) -> Result<&'a str, Failed> {
        let bytes = self.budget.check(self.slice())?;
        self.check_max(bytes.len(), "bytes")?;

        core::str::from_utf8(bytes).map_err(|error| self.fail(error.into()))
    }

    #[inline]
    fn list<T: Pak>(&mut self, item: usize, wipe: fn(&mut Vec<T>, bool)) -> Result<Vec<T>, Failed> {
        let (count, packed) = self.count()?;
        if count == 0 && !packed {
            return Ok(Vec::new());
        }

        if const { !T::BYTE } {
            self.check(self.budget.count_items(count))?;
        }
        self.charge(item.saturating_mul(count))?;
        self.rows::<T, _>(|reader| T::get_list(reader, count, packed, wipe))
    }

    fn raw_bytes(&mut self) -> Result<Option<&'a [u8]>, Failed> {
        let before = self.rest;
        let (count, packed) = self.count()?;
        if count == 0 && !packed {
            return Ok(Some(&[]));
        }
        if packed {
            self.check(self.check_table(count))?;
            if self.rest.split_off_first() != Some(&u8::RAW) {
                self.rest = before;
                return Ok(None);
            }
        }

        self.charge(const { slot::<u8>() }.saturating_mul(count))?;
        self.deeper::<u8, _>(|reader| reader.budget.check(reader.take(count)))
            .map(Some)
    }

    #[inline]
    fn fill<T: Pak, F: Fill<T>>(&mut self, into: &mut F, item: usize) -> Result<usize, Failed> {
        let (count, packed) = self.count()?;
        if const { F::ROOM < usize::MAX } {
            self.check(self.budget.within(count, F::ROOM, "values"))?;
        }
        if count == 0 && !packed {
            return Ok(0);
        }

        if const { !(T::BYTE && F::LIST) } {
            self.check(self.budget.count_items(count))?;
        }
        self.charge(item.saturating_mul(count))?;
        self.rows::<T, _>(|reader| reader.fill_rows(count, packed, into))?;
        Ok(count)
    }

    #[inline]
    fn boxed<T: Pak>(&mut self) -> Result<T, Failed> {
        self.charge(const { slot::<T>() })?;
        self.deeper::<T, _>(T::get_from)
    }

    #[inline]
    fn array<T: Pak, const N: usize>(&mut self) -> Result<[T; N], Failed> {
        super::impls::array(self.budget, self.secret, || T::get_from(self))
    }

    #[inline]
    fn numbers<T: Number, const N: usize>(&mut self, values: &mut [T; N]) -> Result<(), Failed> {
        T::read_all(self, values)
    }

    #[cfg_attr(fast, inline(always))]
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], Failed> {
        self.budget.check(self.array())
    }
}

#[inline]
fn length(value: u64) -> Result<usize, PakError> {
    match usize::try_from(value) {
        Ok(length) => Ok(length),
        Err(_) => Err(PakError::invalid("number out of range", Some(value))),
    }
}

#[cfg_attr(fast, inline(always))]
pub fn read_varint(bytes: &mut &[u8]) -> Result<u64, PakError> {
    let all = *bytes;
    if let Some((&first, rest)) = all.split_first()
        && first < 0x80
    {
        *bytes = rest;
        return Ok(u64::from(first));
    }

    let (value, rest) = long_varint(all)?;
    *bytes = rest;
    Ok(value)
}

// Pass the slice by value so the caller can keep the reader in registers.
#[inline(never)]
fn long_varint(bytes: &[u8]) -> Result<(u64, &[u8]), PakError> {
    let mut value = 0;

    for (index, &byte) in bytes.iter().enumerate().take(10) {
        if index == 9 && byte > 1 {
            break;
        }
        value |= u64::from(byte & 0x7f) << (7 * index);

        if byte < 0x80 {
            if byte == 0 {
                break;
            }
            return Ok((value, &bytes[index + 1..]));
        }
    }

    if bytes.len() < 10 && bytes.iter().all(|&byte| byte >= 0x80) {
        return Err(truncated());
    }
    Err(PakError::invalid("invalid LEB128 number", None))
}

#[cold]
fn truncated() -> PakError {
    PakError::from(PakReason::Truncated)
}
