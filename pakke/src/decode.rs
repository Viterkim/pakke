use super::{
    CALL_MEMORY, Encode, Failed, Fill, Guard, ITEMS, Number, PADDING, Pak, PakError, PakReason,
    Reader, Slots, Source, WHOLE, deeper, levels, memory_budget, own_levels, slot,
    table::{
        Columns,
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

/// Reads one message from [`encode`](crate::encode()).
///
/// There's no type in the bytes, so swapping two `u32` fields just gives you the wrong numbers. For files use
/// [`save`](crate::save()) and [`load`](crate::load()).
///
/// # Limits
///
/// A few bytes can mean millions of items, so a message can use 16 MiB plus 512 bytes per input byte. Put
/// `#[pak(max_len = 4096, max_items = 100)]` on the type for less than that. A `Box` or a map can still abort on a full
/// heap.
///
/// Don't decode untrusted recursive data on a small chip. You can run out of stack before pakke stops at 128 levels.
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
    left: u64,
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
            Some(outer) => self.budget.go_back(*outer),
            None => self.budget.left.set(IDLE),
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
            left: Cell::new(IDLE),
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
        self.left.get() == IDLE
    }

    #[inline]
    pub fn start(&self, limit: u64, levels: usize) -> Result<Restore<'_>, PakError> {
        let limit = limit.min(IDLE - 1);
        if self.left.get() != IDLE {
            return self.start_nested(limit, levels);
        }

        self.left.set(limit);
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
            left: self.left.get(),
            limit: self.limit.get(),
            depth: self.depth.get(),
            items: self.items.replace(u64::MAX),
            max_items: self.max_items.replace(u64::MAX),
            // This one can be from a stranger, unless `same_program::decode` just said it isn't.
            trusted: self.trusted.replace(self.trust_next.replace(false)),
            // A Drop can decode while the message around it is already failing.
            error: self.error.take(),
        };

        let (limit, depth) = (limit.min(outer.left), outer.depth);
        let restore = Restore {
            budget: self,
            outer: Some(Box::new(outer)),
        };
        self.left.set(limit);
        self.limit.set(limit);
        self.depth.set(deeper(depth, levels)?);
        Ok(restore)
    }

    #[cold]
    #[inline(never)]
    fn go_back(&self, outer: Outer) {
        let left = outer.left - self.limit.get() + self.left.get();
        self.left.set(left);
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
        self.limited::<T, _>(bytes.len(), || self.read_all(bytes))
    }

    #[inline]
    pub fn limited<T: Pak, R>(
        &self,
        length: usize,
        read: impl FnOnce() -> Result<R, PakError>,
    ) -> Result<R, PakError> {
        struct Back<'a>(&'a Budget);
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.0.items.set(u64::MAX);
                self.0.max_items.set(u64::MAX);
            }
        }

        if const { T::MAX_BYTES < usize::MAX } {
            self.within(length, T::MAX_BYTES, WHOLE)?;
        }
        if const { T::MAX_ITEMS == usize::MAX } {
            return read();
        }

        let _back = Back(self);
        self.items.set(T::MAX_ITEMS as u64);
        self.max_items.set(T::MAX_ITEMS as u64);
        read()
    }

    pub fn decode_converted<T: Pak>(&self, bytes: &[u8], limit: u64) -> Result<T, PakError> {
        let _restore = self.start(limit, const { own_levels::<T>() })?;
        // Converted bytes aren't packed, so their length says nothing about `max_len`. The old ones got checked.
        self.limited::<T, _>(0, || self.read_all(bytes))
    }

    #[inline]
    fn read_all<T: Pak>(&self, bytes: &[u8]) -> Result<T, PakError> {
        let mut reader = Reader {
            rest: bytes,
            total: bytes.len(),
            budget: self,
            depth: self.depth.get(),
            secret: self.secret.get(),
        };

        let mut value = match T::get_from(&mut reader) {
            Ok(value) => value,
            Err(failed) => {
                #[cfg(feature = "zeroize")]
                self.saw_message(bytes);
                return Err(self.why(failed));
            }
        };
        if !reader.rest.is_empty()
            && let Err(error) = self.padding(&reader)
        {
            #[cfg(feature = "zeroize")]
            self.saw_message(bytes);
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
        let Some(left) = self.left.get().checked_sub(bytes as u64) else {
            let max = usize::try_from(self.limit.get()).unwrap_or(usize::MAX);
            return Err(PakReason::TooMuchMemory { max }.into());
        };

        self.left.set(left);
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
    pub fn count_items(&self, count: usize) -> Result<(), PakError> {
        match self.items.get().checked_sub(count as u64) {
            Some(left) => {
                self.items.set(left);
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
        self.left.set(self.left.get() + bytes as u64);
    }

    #[cfg_attr(fast, inline(always))]
    pub fn check<T>(&self, result: Result<T, PakError>) -> Result<T, Failed> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(self.fail(error)),
        }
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
    pub fn why(&self, _: Failed) -> PakError {
        let error = self.error.take();
        error.unwrap_or_else(|| PakError::invalid("this failed without saying why", None))
    }

    #[cfg_attr(fast, inline(always))]
    pub fn in_secret(&self) -> bool {
        cfg!(feature = "zeroize") && self.secret.get()
    }

    #[cfg(feature = "zeroize")]
    pub fn watch<R>(&self, read: impl FnOnce() -> R) -> (R, Vec<Range<usize>>) {
        struct Back<'a> {
            budget: &'a Budget,
            watched: bool,
            before: Vec<Range<usize>>,
        }
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                let found = self.budget.secrets.take();
                if self.watched {
                    self.before.extend(found);
                }
                self.budget.watched.set(self.watched);
                self.budget.secrets.set(mem::take(&mut self.before));
            }
        }

        let mut back = Back {
            budget: self,
            watched: self.watched.replace(true),
            before: self.secrets.take(),
        };
        let result = read();

        let secrets = self.secrets.take();
        if back.watched {
            back.before.extend_from_slice(&secrets);
        }
        (result, secrets)
    }

    #[cfg(not(feature = "zeroize"))]
    pub fn watch<R>(&self, read: impl FnOnce() -> R) -> (R, Vec<Range<usize>>) {
        (read(), Vec::new())
    }

    #[cfg(feature = "zeroize")]
    #[cold]
    pub fn saw_secret(&self, bytes: Range<usize>) {
        let mut secrets = self.secrets.take();
        secrets.push(bytes);
        self.secrets.set(secrets);
    }

    /// Hides all of the message in `explain`. An older one can have its secret in another place, and after an error
    /// nobody knows what's in the part that wasn't read.
    #[cfg(feature = "zeroize")]
    pub fn saw_message(&self, bytes: &[u8]) {
        if self.watched.get() {
            let start = bytes.as_ptr() as usize;
            self.saw_secret(start..start + bytes.len());
        }
    }

    #[inline]
    pub fn foreign<R>(&self, depth: usize, secret: bool, run: impl FnOnce() -> R) -> R {
        struct Back<'a> {
            budget: &'a Budget,
            depth: usize,
            secret: bool,
        }
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.budget.depth.set(self.depth);
                self.budget.secret.set(self.secret);
            }
        }

        let back = Back {
            budget: self,
            depth: self.depth.replace(depth),
            secret: self.secret.get(),
        };
        self.secret.set(secret || back.secret);
        run()
    }
}

impl<'a> Reader<'a> {
    #[doc(hidden)]
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// How much of the message is read. In a long list it can start over from 0, each field is kept together there.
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
            self.budget.saw_message(self.rest);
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
        let Ok(bytes) = self.take(length) else {
            #[cfg(feature = "zeroize")]
            self.budget.saw_message(self.rest);
            return Err(truncated());
        };

        Ok(Self {
            rest: bytes,
            total: start + length,
            ..*self
        })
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
    pub(super) fn count(&mut self, max: usize) -> Result<(usize, bool), Failed> {
        let twice = self.unsigned();
        let twice = self.check(twice)?;
        let count = self.check(length(twice / 2))?;
        self.check(self.budget.within(count, max, "values"))?;

        Ok((count, twice % 2 == 1))
    }

    pub(super) fn rows<T: Pak, F: Fill<T>>(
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

    /// Calls `read` with 0 rows first, to make room.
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
        let mut left = count;

        while left > 0 {
            let rows = left.min(chunk);
            let opened = table.open(columns, slots, rows, self);
            self.check(opened)?;

            if left == count {
                read(self.budget, &mut table, 0)?;
            }
            left -= rows;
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
        self.plain_numbers(count, N::ZERO, |reader, values| N::read_all(reader, values))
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
        let (&header, rest) = self.rest.split_first()?;
        let raw = packed && count > 0 && !self.secret && header == 8 * T::LIST.bytes;
        if !raw {
            return None;
        }

        let size = size_of::<[[T; N]; M]>().checked_mul(count)?;
        let (bytes, rest) = rest.split_at_checked(size)?;
        let values = T::of_rows(bytes)?;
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
        // A handwritten type in a secret can hold a message from before it was one, so that one can have a table.
        let secret = self.secret && !self.budget.secret.get();
        if count == 0 || secret {
            return Err(PakError::invalid("this list can't have columns", None));
        }
        Ok(())
    }

    /// Reads a nested value, counting it against the depth and memory limits.
    #[inline]
    pub fn read<T: Pak>(&mut self) -> Result<T, PakError> {
        self.budget.charge(const { slot::<T>() })?;
        // When somebody caught a panic in here `self.depth` is still too deep, the one in the budget isn't.
        let outer = self.budget.depth.get();
        self.depth = deeper(outer, const { own_levels::<T>().saturating_sub(1) })?;
        let value = T::get_from(self);

        self.depth = outer;
        value.map_err(|failed| self.budget.why(failed))
    }

    #[inline]
    pub fn byte(&mut self) -> Result<u8, PakError> {
        let (&byte, rest) = self.rest.split_first().ok_or_else(truncated)?;

        self.rest = rest;
        Ok(byte)
    }

    /// Reads the next `count` bytes without copying them.
    #[inline]
    pub fn take(&mut self, count: usize) -> Result<&'a [u8], PakError> {
        let (taken, rest) = self.rest.split_at_checked(count).ok_or_else(truncated)?;

        self.rest = rest;
        Ok(taken)
    }

    #[inline]
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], PakError> {
        let (taken, rest) = self.rest.split_first_chunk().ok_or_else(truncated)?;

        self.rest = rest;
        Ok(*taken)
    }

    /// Reads what [`Writer::length`](crate::Writer::length) wrote.
    #[inline]
    pub fn length(&mut self) -> Result<usize, PakError> {
        length(self.unsigned()?)
    }

    /// Reads what [`Writer::unsigned`](crate::Writer::unsigned) wrote.
    #[inline]
    pub fn unsigned(&mut self) -> Result<u64, PakError> {
        read_varint(&mut self.rest)
    }

    /// Reads what [`Writer::signed`](crate::Writer::signed) wrote.
    #[inline]
    pub fn signed(&mut self) -> Result<i64, PakError> {
        let value = self.unsigned()?;

        Ok((value >> 1) as i64 ^ -((value & 1) as i64))
    }

    /// Reads what [`Writer::unsigned_wide`](crate::Writer::unsigned_wide) wrote.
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

    /// Reads what [`Writer::signed_wide`](crate::Writer::signed_wide) wrote.
    pub fn signed_wide(&mut self) -> Result<i128, PakError> {
        let value = self.unsigned_wide()?;

        Ok((value >> 1) as i128 ^ -((value & 1) as i128))
    }

    /// Reads what [`Writer::slice`](crate::Writer::slice) wrote, without copying the bytes.
    #[inline]
    pub fn slice(&mut self) -> Result<&'a [u8], PakError> {
        let length = self.length()?;

        self.take(length)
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
            // The match on the tag has to refuse the ones past the last variant anyway.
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
    fn text(&mut self, max: usize) -> Result<&'a str, Failed> {
        let bytes = self.budget.check(self.slice())?;
        self.check(self.budget.within(bytes.len(), max, "bytes"))?;

        match core::str::from_utf8(bytes) {
            Ok(text) => Ok(text),
            Err(error) => Err(self.fail(error.into())),
        }
    }

    #[inline]
    fn list<T: Pak>(
        &mut self,
        max: usize,
        item: usize,
        wipe: fn(&mut Vec<T>, bool),
    ) -> Result<Vec<T>, Failed> {
        let (count, packed) = self.count(max)?;
        if count == 0 && !packed {
            return Ok(Vec::new());
        }

        if const { !T::BYTE } {
            self.check(self.budget.count_items(count))?;
        }
        self.charge(item.saturating_mul(count))?;
        self.deeper::<T, _>(|reader| T::get_list(reader, count, packed, wipe))
    }

    #[inline]
    fn fill<T: Pak>(
        &mut self,
        into: &mut impl Fill<T>,
        max: usize,
        item: usize,
    ) -> Result<usize, Failed> {
        let (count, packed) = self.count(max)?;
        if count == 0 && !packed {
            return Ok(0);
        }

        if !(T::BYTE && is_list(into)) {
            self.check(self.budget.count_items(count))?;
        }
        self.charge(item.saturating_mul(count))?;
        self.deeper::<T, _>(|reader| reader.rows(count, packed, into))?;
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

const fn is_list<T, F: Fill<T>>(_: &F) -> bool {
    F::LIST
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

// By value, so the reader around it can stay in registers.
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
