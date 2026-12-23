use super::{
    CALL_MEMORY, Encode, Failed, Fill, Guard, Number, PADDING, Pak, PakError, PakReason, Reader,
    Slots, Source, deeper, levels, memory_budget, own_levels, slot,
    table::{
        Columns,
        column::{fill_numbers, number_arrays, numbers},
        read::Table,
    },
    types::Budget,
};
use alloc::{string::String, vec::Vec};
#[cfg(feature = "zeroize")]
use core::mem;
use core::{any::type_name, cell::Cell, mem::ManuallyDrop, ops::Range};

/// Reads a `T` back from bytes [`encode`](crate::encode()) made from the same type.
#[track_caller]
pub fn decode<T: Pak>(bytes: &[u8]) -> Result<T, (PakError, String)> {
    match Budget::with(|budget| budget.decode(bytes, memory_budget(bytes.len()))) {
        Ok(value) => Ok(value),
        Err(error) => Err(error.reported("decode", type_name::<T>())),
    }
}

/// The `decode_data` of everything with a derive.
#[inline]
pub fn decode_derived<T: Pak>(reader: &mut Reader<'_>) -> Result<T, PakError> {
    T::get_from(reader).map_err(|failed| reader.why(failed))
}

const IDLE: u64 = u64::MAX;

/// Gives back what a message inside another one didn't use, also when somebody's code panics.
pub struct Restore<'a> {
    budget: &'a Budget,
    left: u64,
    limit: u64,
    depth: usize,
    /// 0 or 1. With a bool the `Result` around this puts its tag in there, and copying that in odd
    /// pieces makes every small decode 20 cycles slower.
    trusted: usize,
    converted: usize,
    error: Option<PakError>,
}
impl Drop for Restore<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.left != IDLE {
            return self.nested();
        }

        self.budget.left.set(IDLE);
    }
}
impl Restore<'_> {
    #[cold]
    #[inline(never)]
    fn nested(&mut self) {
        let left = self.left - self.budget.limit.get() + self.budget.left.get();
        self.budget.left.set(left);
        self.budget.limit.set(self.limit);
        self.budget.depth.set(self.depth);
        self.budget.trusted.set(self.trusted != 0);
        self.budget.converted.set(self.converted != 0);

        if self.error.is_some() {
            self.budget.error.set(self.error.take());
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
            secret: Cell::new(false),
            trusted: Cell::new(false),
            trust_next: Cell::new(false),
            converted: Cell::new(false),
            #[cfg(feature = "zeroize")]
            watched: Cell::new(false),
            #[cfg(feature = "zeroize")]
            secrets: ManuallyDrop::new(Cell::new(Vec::new())),
            error: ManuallyDrop::new(Cell::new(None)),
        }
    }

    /// No message on this thread, so the next one isn't inside another.
    pub fn is_idle(&self) -> bool {
        self.left.get() == IDLE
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

    /// Starts a message that can use this much memory, or carries on in the one we're in.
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
            left: IDLE,
            limit: 0,
            depth: 0,
            trusted: 0,
            converted: 0,
            error: None,
        })
    }

    // A message on its own is as big as the program made it. One inside a message can repeat.
    #[cold]
    #[inline(never)]
    fn start_nested(&self, limit: u64, levels: usize) -> Result<Restore<'_>, PakError> {
        let restore = Restore {
            budget: self,
            left: self.left.get(),
            limit: self.limit.get(),
            depth: self.depth.get(),
            // Somebody else could have sent this one, unless `same_program::decode` just said so.
            trusted: self.trusted.replace(self.trust_next.replace(false)).into(),
            converted: self.converted.replace(false).into(),
            // A Drop can decode while the message around it is already failing.
            error: self.error.take(),
        };

        let limit = limit.min(restore.left);
        self.left.set(limit);
        self.limit.set(limit);
        self.depth.set(deeper(restore.depth, levels)?);
        Ok(restore)
    }

    #[inline]
    pub fn decode<T: Pak>(&self, bytes: &[u8], limit: u64) -> Result<T, PakError> {
        let _restore = self.start(limit, const { own_levels::<T>() })?;
        self.read_all(bytes)
    }

    /// For bytes that `decode_from` made. In there two keys of a map can't turn into one without a word.
    pub fn decode_converted<T: Pak>(&self, bytes: &[u8], limit: u64) -> Result<T, PakError> {
        struct Back<'a>(&'a Budget);
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.0.converted.set(false);
            }
        }

        let _restore = self.start(limit, const { own_levels::<T>() })?;
        let _back = Back(self);
        self.converted.set(true);
        self.read_all(bytes)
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

    /// What a message ends with when its value needs more memory than its size would allow.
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

    /// Something that was only there for a moment is gone again.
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

    /// The error behind a [`Failed`].
    #[cold]
    pub fn why(&self, _: Failed) -> PakError {
        let error = self.error.take();
        error.unwrap_or_else(|| PakError::invalid("this failed without saying why", None))
    }

    /// For tables. A secret never writes one, but it can hold a message from before it was a secret.
    #[cfg_attr(fast, inline(always))]
    pub fn in_secret(&self) -> bool {
        cfg!(feature = "zeroize") && self.secret.get()
    }

    /// Reads something and says where the secrets in it were. The ones in a message inside a
    /// handwritten type too, and those can be in bytes that aren't ours.
    #[cfg(feature = "zeroize")]
    pub fn watch<R>(&self, read: impl FnOnce() -> R) -> (R, Vec<Range<usize>>) {
        struct Back<'a> {
            budget: &'a Budget,
            watched: bool,
            before: Vec<Range<usize>>,
        }
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                // There's only some left when their code panicked.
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

    /// For a message that has to stay hidden, all of it. An older one can have a secret where the type has something
    /// else now. And a handwritten type can carry on after a message in it failed, nobody knows what's in the part
    /// that wasn't read then.
    #[cfg(feature = "zeroize")]
    pub fn saw_message(&self, bytes: &[u8]) {
        if self.watched.get() {
            let start = bytes.as_ptr() as usize;
            self.saw_secret(start..start + bytes.len());
        }
    }

    /// Runs somebody else's code from this depth.
    #[inline]
    pub fn foreign<R>(&self, depth: usize, secret: bool, run: impl FnOnce() -> R) -> R {
        // Their code can panic, and this thread can still decode after that.
        struct Back<'a> {
            budget: &'a Budget,
            depth: usize,
            secret: bool,
            converted: bool,
        }
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.budget.depth.set(self.depth);
                self.budget.secret.set(self.secret);
                self.budget.converted.set(self.converted);
            }
        }

        let back = Back {
            budget: self,
            depth: self.depth.replace(depth),
            secret: self.secret.get(),
            // What they wrote only gets copied, so they read it like always.
            converted: self.converted.replace(false),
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

    /// How much of the message is read. In a list it can start over from 0, a long one keeps each field together.
    pub fn position(&self) -> usize {
        self.total - self.rest.len()
    }

    /// The same message, on some bytes from the middle of it.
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

    /// The error for a handwritten impl, or for whoever called one.
    #[doc(hidden)]
    pub fn why(&self, failed: Failed) -> PakError {
        self.budget.why(failed)
    }

    #[inline]
    pub(super) fn custom<T: Pak>(&mut self) -> Result<T, Failed> {
        self.charge(T::MEMORY.max(CALL_MEMORY))?;
        self.deeper::<T, _>(|reader| {
            let budget = reader.budget;
            let (depth, secret) = (reader.depth, reader.secret);
            budget.check(budget.foreign(depth, secret, || T::decode_data(reader)))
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

    /// How many items are in a list, and if they're in a table.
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

    /// One copy for all types. `read` gets asked to make room first, with 0 rows.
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
            self.check(table.close())?;
        }
        Ok(())
    }

    /// The same without going through rows.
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

    /// Matrices with nothing packed, or nothing at all when it's anything else.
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

    // A table would keep a copy of what's in the secret.
    pub(super) fn check_table(&self, count: usize) -> Result<(), PakError> {
        // Somebody else's code in a secret can have a message from before it was one.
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
        // Ours is still too deep after a panic that they caught.
        let outer = self.budget.depth.get();
        self.depth = deeper(outer, const { own_levels::<T>().saturating_sub(1) })?;
        let value = T::get_from(self);

        self.depth = outer;
        value.map_err(|failed| self.budget.why(failed))
    }

    /// Reads one byte.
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

    /// Reads the next `N` bytes.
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

    #[cfg_attr(fast, inline(always))]
    fn stream(&mut self) -> Result<&mut Reader<'a>, Failed> {
        Ok(self)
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
            // Whoever matches on it has to refuse the ones past the last variant anyway.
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
