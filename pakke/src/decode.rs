use super::{
    DEPTH_BYTES, MAX_DEPTH, Pak, PakError, Reader, Unpack, memory_budget, types::Budget,
    value_budget, wire_memory,
};
#[cfg(feature = "std")]
use alloc::rc::Rc;
use alloc::{string::String, vec::Vec};
use core::cell::Cell;

/// Reads a `T` back from bytes [`encode`](crate::encode()) made from the same type.
#[track_caller]
pub fn decode<T: Pak>(bytes: &[u8]) -> Result<T, (PakError, String)> {
    match decode_value(bytes) {
        Ok(value) => Ok(value),
        Err(error) => Err(error.reported::<T>("decode")),
    }
}

pub fn decode_value<T: Pak>(bytes: &[u8]) -> Result<T, PakError> {
    #[cfg(feature = "std")]
    let budget = {
        std::thread_local! {
            static BUDGET: Rc<Budget> = Rc::default();
        }
        BUDGET.try_with(Rc::clone).unwrap_or_default()
    };

    #[cfg(not(feature = "std"))]
    let budget = Budget::default();

    budget.decode(bytes)
}

const IDLE: usize = usize::MAX;

struct Restore<'a> {
    budget: &'a Budget,
    outer: usize,
    limit: usize,
    over: bool,
}
impl Drop for Restore<'_> {
    #[inline]
    fn drop(&mut self) {
        let outer = if self.outer == IDLE {
            IDLE
        } else {
            self.outer - self.limit + self.budget.left.get()
        };

        self.budget.left.set(outer);
        self.budget
            .over
            .set(self.over || (self.outer == self.limit && self.budget.over.get()));
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            left: Cell::new(IDLE),
            over: Cell::new(false),
        }
    }
}
impl Budget {
    #[inline]
    fn decode<T: Pak>(&self, bytes: &[u8]) -> Result<T, PakError> {
        let outer = self.left.get();
        let limit = memory_budget(bytes.len()).min(outer).min(IDLE - 1);
        let _restore = Restore {
            budget: self,
            outer,
            limit,
            over: self.over.get(),
        };

        let Some(left) = limit.checked_sub(wire_memory(bytes.len())) else {
            self.left.set(limit);
            self.over.set(true);
            return Err(super::PakReason::TooMuchMemory { max: limit }.into());
        };

        self.left.set(left);
        self.over.set(false);

        let mut reader = Reader {
            memory_limit: limit,
            budget: self,
            rest: bytes,
            total: bytes.len(),
            depth: 0,
            values: Default::default(),
        };

        match reader.read::<T>() {
            Ok(_) if self.over.get() => Err(super::PakReason::TooMuchMemory { max: limit }.into()),
            Ok(_) if !reader.rest.is_empty() => {
                Err(super::PakReason::ExtraBytes(reader.rest.len()).into())
            }
            Err(error) if self.over.get() && !error.over_budget() => {
                Err(super::PakReason::MemoryDuringDecode {
                    limit,
                    error: error.reason,
                }
                .into())
            }
            result => result,
        }
    }
}

impl<'a> Reader<'a> {
    #[doc(hidden)]
    pub fn position(&self) -> usize {
        self.total - self.rest.len()
    }

    /// Reads a nested value, counting it against the depth and memory limits.
    #[inline]
    pub fn read<T: Pak>(&mut self) -> Result<T, PakError> {
        self.read_with(T::decode_data)
    }

    #[inline]
    pub(super) fn read_with<T: Pak>(
        &mut self,
        decode: impl FnOnce(&mut Self) -> Result<T, PakError>,
    ) -> Result<T, PakError> {
        self.read_paying(memory::<T>(), decode)
    }

    #[doc(hidden)]
    #[inline(always)]
    pub fn read_field<T: Pak, const COLUMNS: bool>(
        &mut self,
        unpack: &mut Unpack<'_>,
    ) -> Result<T, PakError> {
        if COLUMNS && const { T::ROW.fixed.is_some() } && !unpack.fixed.is_empty() {
            return T::decode_row::<true>(self, unpack);
        }

        if COLUMNS && const { T::ROW.packed } {
            self.charge(T::MEMORY.saturating_sub(T::INLINE))?;
            return T::decode_row::<true>(self, unpack);
        }

        self.read()
    }

    // The map already paid for the slot, so only charge what comes on top, like the counts in an Arc.
    pub(super) fn read_slot<T: Pak>(&mut self) -> Result<T, PakError> {
        self.nest::<T, _>(|reader| {
            reader.read_paying(memory::<T>().saturating_sub(size_of::<T>()), T::decode_data)
        })
    }

    #[inline(always)]
    pub(super) fn nest<T, R>(
        &mut self,
        decode: impl FnOnce(&mut Self) -> Result<R, PakError>,
    ) -> Result<R, PakError> {
        if const { size_of::<T>() < DEPTH_BYTES } {
            return decode(self);
        }

        let outer = self.depth;
        self.depth = super::nest(outer, size_of::<T>())?;
        let result = decode(self);

        self.depth = outer;
        result
    }

    #[inline]
    fn read_paying<T: Pak>(
        &mut self,
        bytes: usize,
        decode: impl FnOnce(&mut Self) -> Result<T, PakError>,
    ) -> Result<T, PakError> {
        self.enter()?;

        let value = self.charge(bytes).and_then(|()| decode(self));

        self.depth -= 1;
        value
    }

    #[inline]
    pub(super) fn read_elements<T: Pak>(
        &mut self,
        count: usize,
        mut decode: impl FnMut(&mut Self) -> Result<T, PakError>,
    ) -> Result<Vec<T>, PakError> {
        if count == 0 {
            return Ok(Vec::new());
        }

        self.check_elements::<T>(count)?;
        let mut values = reserve(count)?;

        self.depth += 1;
        let result = (0..count).try_for_each(|_| {
            self.values.enter(self.position())?;
            values.push(decode(self)?);
            Ok(())
        });

        self.depth -= 1;
        result.map(|()| values)
    }

    #[inline]
    pub(super) fn check_elements<T: Pak>(&mut self, count: usize) -> Result<(), PakError> {
        if count == 0 {
            return Ok(());
        }
        if self.depth >= MAX_DEPTH {
            return Err(super::PakReason::TooDeep { max: MAX_DEPTH }.into());
        }

        let limit = value_budget(self.total);
        if count > limit.saturating_sub(self.values.count) {
            return Err(super::PakReason::TooManyValues { max: limit }.into());
        }

        // Growing a Vec can keep both buffers alive. Pay for every slot before
        // allocating once so nested reads can't spend the same memory.
        self.charge_elements::<T>(count)
    }

    #[inline]
    pub(super) fn charge_elements<T: Pak>(&mut self, count: usize) -> Result<(), PakError> {
        self.charge(memory::<T>().max(size_of::<T>()).saturating_mul(count))
    }

    #[inline]
    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), PakError> {
        if bytes == 0 {
            return Ok(());
        }

        let Some(left) = self.budget.left.get().checked_sub(bytes) else {
            self.budget.over.set(true);
            return Err(super::PakReason::TooMuchMemory {
                max: self.memory_limit,
            }
            .into());
        };

        self.budget.left.set(left);
        Ok(())
    }

    #[cfg_attr(not(target_family = "wasm"), inline)]
    fn enter(&mut self) -> Result<(), PakError> {
        if self.depth >= MAX_DEPTH {
            return Err(super::PakReason::TooDeep { max: MAX_DEPTH }.into());
        }

        // Only count bytes already read so trailing garbage can't buy extra work.
        self.values.enter(self.position())?;
        self.depth += 1;
        Ok(())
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
        Ok(usize::try_from(self.unsigned()?)?)
    }

    /// Reads what [`Writer::unsigned`](crate::Writer::unsigned) wrote.
    #[inline]
    pub fn unsigned(&mut self) -> Result<u64, PakError> {
        if let Some((&first, rest)) = self.rest.split_first()
            && first < 0x80
        {
            self.rest = rest;
            return Ok(u64::from(first));
        }

        self.unsigned_long()
    }

    #[inline(never)]
    fn unsigned_long(&mut self) -> Result<u64, PakError> {
        let first = self.byte()?;
        let mut value = u64::from(first & 0x7f);

        for shift in (7..64).step_by(7) {
            let byte = self.byte()?;

            if shift == 63 && byte > 1 {
                break;
            }

            value |= u64::from(byte & 0x7f) << shift;

            if byte < 0x80 {
                if byte == 0 {
                    break;
                }
                return Ok(value);
            }
        }

        Err(PakError::from(super::PakReason::InvalidNumber))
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

        Err(PakError::from(super::PakReason::InvalidNumber))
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

fn memory<T: Pak>() -> usize {
    if T::MEMORY == T::INLINE {
        size_of::<T>()
    } else {
        T::MEMORY
    }
}

pub fn reserve<T>(count: usize) -> Result<Vec<T>, PakError> {
    let mut values = Vec::new();
    if let Err(error) = values.try_reserve_exact(count) {
        return Err(super::PakReason::Allocation { count, error }.into());
    }

    Ok(values)
}

#[cold]
fn truncated() -> PakError {
    PakError::from(super::PakReason::Truncated)
}
