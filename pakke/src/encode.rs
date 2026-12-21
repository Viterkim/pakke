use super::{DEPTH_BYTES, MAX_DEPTH, Pack, Pak, PakError, Writer, memory_budget, wire_memory};
use alloc::{borrow::Cow, string::String, vec::Vec};

/// Turns a value into bytes. A slice gives the same bytes as a `Vec`, and a `str` the same as a `String`.
#[track_caller]
pub fn encode<T: Encode + ?Sized>(value: &T) -> Result<Vec<u8>, (PakError, String)> {
    match value.encode_root() {
        Ok(value) => Ok(value),
        Err(error) => Err(error.reported::<T>("encode")),
    }
}

/// What [`encode`] takes: a [`Pak`] value, a slice of them or a `str`.
#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}`",
    note = "put `#[derive(Pak)]` on it when it's your own type",
    note = "when you already have a reference, pass it without another `&`"
)]
pub trait Encode: sealed::Sealed {
    #[doc(hidden)]
    fn encode_root(&self) -> Result<Vec<u8>, PakError>;
}
mod sealed {
    pub trait Sealed {}
}
impl<T: Pak> sealed::Sealed for T {}
impl<T: Pak> sealed::Sealed for [T] {}
impl sealed::Sealed for str {}

impl<T: Pak> Encode for T {
    #[inline]
    fn encode_root(&self) -> Result<Vec<u8>, PakError> {
        encode_value(self)
    }
}
impl<T: Pak> Encode for [T] {
    fn encode_root(&self) -> Result<Vec<u8>, PakError> {
        encode_with(T::slice_capacity(self.len()), |writer| {
            writer.enter()?;
            let result = T::encode_slice(self, writer);

            writer.depth -= 1;
            result
        })
    }
}
impl Encode for str {
    fn encode_root(&self) -> Result<Vec<u8>, PakError> {
        encode_value(&Cow::Borrowed(self))
    }
}

pub fn encode_value<T: Pak>(value: &T) -> Result<Vec<u8>, PakError> {
    encode_with(value.initial_capacity(), |writer| writer.write(value))
}

#[inline]
fn encode_with(
    capacity: usize,
    write: impl Fn(&mut Writer) -> Result<(), PakError>,
) -> Result<Vec<u8>, PakError> {
    match encode_lists(capacity, &write, false) {
        Ok(bytes) => Ok(bytes),
        Err(error) => retry(capacity, &write, error),
    }
}

// A packed list can be too small to pay for its rows on the other end, plain rows buy more.
#[cold]
#[inline(never)]
fn retry(
    capacity: usize,
    write: &impl Fn(&mut Writer) -> Result<(), PakError>,
    error: PakError,
) -> Result<Vec<u8>, PakError> {
    if !error.over_budget() {
        return Err(error);
    }

    encode_lists(capacity, write, true)
}

#[inline]
fn encode_lists(
    capacity: usize,
    write: &impl Fn(&mut Writer) -> Result<(), PakError>,
    plain: bool,
) -> Result<Vec<u8>, PakError> {
    let mut writer = Writer {
        plain,
        memory: 0,
        bytes: Vec::with_capacity(capacity),
        depth: 0,
        values: Default::default(),
    };

    write(&mut writer)?;

    let limit = memory_budget(writer.bytes.len());
    writer.charge(wire_memory(writer.bytes.len()));
    if writer.memory == usize::MAX || writer.memory > limit {
        return Err(super::PakReason::TooMuchMemory { max: limit }.into());
    }

    Ok(writer.bytes)
}

impl Writer {
    #[doc(hidden)]
    #[inline(always)]
    pub fn write_field<T: Pak, const COLUMNS: bool>(
        &mut self,
        value: &T,
        pack: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        if COLUMNS && const { T::ROW.fixed.is_some() } && !pack.fixed.is_empty() {
            return value.encode_row::<true>(self, pack);
        }

        if COLUMNS && const { T::ROW.packed } {
            self.charge(T::MEMORY.saturating_sub(T::INLINE));
            return value.encode_row::<true>(self, pack);
        }

        self.write(value)
    }

    #[inline]
    pub(super) fn charge(&mut self, size: usize) {
        self.memory = self.memory.saturating_add(size);
    }

    #[doc(hidden)]
    pub fn position(&self) -> usize {
        self.bytes.len()
    }

    /// Writes a nested value, counting it against the depth and memory limits.
    #[inline]
    pub fn write<T: Pak>(&mut self, value: &T) -> Result<(), PakError> {
        self.write_paying(T::MEMORY, value)
    }

    pub(super) fn write_slot<T: Pak>(&mut self, value: &T) -> Result<(), PakError> {
        self.nest::<T>(|writer| writer.write_paying(T::MEMORY.saturating_sub(T::INLINE), value))
    }

    #[inline(always)]
    pub(super) fn nest<T: Pak>(
        &mut self,
        encode: impl FnOnce(&mut Self) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        if const { T::INLINE < DEPTH_BYTES && size_of::<T>() < DEPTH_BYTES } {
            return encode(self);
        }

        let outer = self.depth;
        self.depth = super::nest(outer, T::INLINE.max(size_of::<T>()))?;
        let result = encode(self);

        self.depth = outer;
        result
    }

    #[inline]
    fn write_paying<T: Pak>(&mut self, bytes: usize, value: &T) -> Result<(), PakError> {
        self.enter()?;
        self.charge(bytes);
        let result = value.encode_data(self);

        self.depth -= 1;
        result
    }

    #[inline]
    pub(super) fn write_elements<T: Pak>(
        &mut self,
        values: &[T],
        mut encode: impl FnMut(&mut Self, &T) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        if values.is_empty() {
            return Ok(());
        }
        if self.depth >= MAX_DEPTH {
            return Err(super::PakReason::TooDeep { max: MAX_DEPTH }.into());
        }

        self.charge(T::INLINE.max(T::MEMORY).saturating_mul(values.len()));
        self.depth += 1;
        let result = values.iter().try_for_each(|value| {
            self.values.enter(self.position())?;
            encode(self, value)
        });

        self.depth -= 1;
        result
    }

    #[cfg_attr(not(target_family = "wasm"), inline)]
    fn enter(&mut self) -> Result<(), PakError> {
        if self.depth >= MAX_DEPTH {
            return Err(super::PakReason::TooDeep { max: MAX_DEPTH }.into());
        }

        self.values.enter(self.position())?;
        self.depth += 1;
        Ok(())
    }

    /// Writes a length the way lists and text do.
    #[inline]
    pub fn length(&mut self, length: usize) {
        self.unsigned(length as u64);
    }

    /// Writes LEB128, so anything under 128 is one byte.
    #[inline]
    pub fn unsigned(&mut self, value: u64) {
        if value < 0x80 {
            self.bytes.push(value as u8);
            return;
        }

        self.unsigned_long(value);
    }

    #[inline(never)]
    fn unsigned_long(&mut self, mut value: u64) {
        while value >= 1 << 28 {
            self.bytes.extend_from_slice(&[
                value as u8 | 0x80,
                (value >> 7) as u8 | 0x80,
                (value >> 14) as u8 | 0x80,
                (value >> 21) as u8 | 0x80,
            ]);
            value >>= 28;
        }

        let a = value as u8;
        let b = (value >> 7) as u8;
        let c = (value >> 14) as u8;
        let d = (value >> 21) as u8;

        match value {
            0..128 => self.bytes.push(a),
            128..16384 => self.bytes.extend_from_slice(&[a | 0x80, b]),
            16384..2097152 => self.bytes.extend_from_slice(&[a | 0x80, b | 0x80, c]),
            _ => self
                .bytes
                .extend_from_slice(&[a | 0x80, b | 0x80, c | 0x80, d]),
        }
    }

    /// Writes zigzag LEB128, so small negative numbers stay small too.
    #[inline]
    pub fn signed(&mut self, value: i64) {
        self.unsigned(((value << 1) ^ (value >> 63)) as u64);
    }

    /// Writes a `u128` as LEB128.
    #[inline]
    pub fn unsigned_wide(&mut self, mut value: u128) {
        while value >= 0x80 {
            self.bytes.push(value as u8 | 0x80);
            value >>= 7;
        }

        self.bytes.push(value as u8);
    }

    /// Writes an `i128` as zigzag LEB128.
    #[inline]
    pub fn signed_wide(&mut self, value: i128) {
        self.unsigned_wide(((value << 1) ^ (value >> 127)) as u128);
    }

    /// Writes the length and then the bytes.
    #[inline]
    pub fn slice(&mut self, bytes: &[u8]) {
        self.length(bytes.len());
        self.bytes.extend_from_slice(bytes);
    }
}
