use super::{
    BASE, BLOCK, FIVE, Kind, Lane, Mode, PATCH, STEP, THREE, Unit, length,
    pack::{FIVES, THREES, is_width, load, read_raw},
    plan::FEW,
};
use crate::{Encode, Fill, Guard, Number, PakError, PakReason, Reader, read_varint};
use alloc::{boxed::Box, vec::Vec};
use core::{array, mem};
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

pub fn numbers<N: Number>(reader: &mut Reader<'_>, count: usize) -> Result<Vec<N>, PakError> {
    let mut column = Column::new(N::LIST, 0);
    column.open(reader, count)?;
    if let Some(bytes) = column.raw(count)
        && let Some(values) = N::of_bytes(bytes)
    {
        return Ok(values);
    }
    if let Some(bytes) = column.single_bits(count)
        && let Some(mut values) = N::of_bits(bytes)
    {
        values.truncate(count);
        return Ok(values);
    }

    let mut values = Vec::new();
    Fill::reserve(&mut values, count)?;
    values.resize(count, N::ZERO);

    let mut guard = Guard::new(&mut values, Encode::wipe, reader.is_secret());
    column.numbers(&mut guard)?;
    guard.disarm();
    Ok(values)
}

pub fn fill_numbers<N: Number>(reader: &mut Reader<'_>, values: &mut [N]) -> Result<(), PakError> {
    let mut column = Column::new(N::LIST, 0);
    column.open(reader, values.len())?;
    column.numbers(values)
}

pub fn number_arrays<N: Number, const M: usize>(
    reader: &mut Reader<'_>,
    count: usize,
) -> Result<Vec<[N; M]>, PakError> {
    let total = count.checked_mul(M).ok_or(PakReason::Truncated)?;
    let mut column = Column::new(N::LIST, 0);
    column.open(reader, total)?;

    let mut values = Vec::new();
    Fill::reserve(&mut values, count)?;
    values.resize(count, [N::ZERO; M]);

    let mut guard = Guard::new(&mut values, Encode::wipe, reader.is_secret());
    column.numbers(guard.as_flattened_mut())?;
    guard.disarm();
    Ok(values)
}

#[derive(Clone)]
pub struct Column<'a> {
    /// Goes on past the end of the column, because `load` takes 8 bytes at a time.
    bytes: &'a [u8],
    pub kind: Kind,
    pub mode: Mode,
    pub width: u32,
    pub base: u64,
    pub step: u64,
    /// The bits can hold more than the type allows, so every number gets checked.
    loose: bool,
    /// How far above the base a number can be.
    most: u64,
    /// Every row is the same number, so the units of the first block get used again.
    pub done: bool,
    pub unit: usize,
    pub patches: Option<Box<Patches<'a>>>,
}

#[derive(Clone, Default)]
pub struct Patches<'a> {
    bytes: &'a [u8],
    extra: u8,
    left: usize,
    ahead: usize,
    missing: u64,
}

impl<'a> Column<'a> {
    pub fn new(kind: Kind, unit: usize) -> Self {
        Self {
            bytes: &[],
            kind,
            mode: Mode::Bits,
            width: 0,
            base: 0,
            step: 0,
            loose: false,
            most: kind.span,
            done: false,
            unit,
            patches: None,
        }
    }

    pub fn open(&mut self, reader: &mut Reader<'a>, rows: usize) -> Result<(), PakError> {
        let kind = self.kind;
        let header = reader.byte()?;
        let (mut mode, width, based) = match header {
            0..BASE => (Mode::Bits, header, false),
            BASE..STEP => (Mode::Bits, header - BASE, true),
            STEP..FIVE => (Mode::Steps, header - STEP, true),
            FIVE..THREE => (Mode::FIVE, 0, header != FIVE),
            THREE..PATCH => (Mode::THREE, 0, header != THREE),
            PATCH.. => (Mode::Patched { extra: 0 }, header - PATCH, true),
        };

        let width = u32::from(width);
        let lane_bits = 8 * u32::from(kind.bytes);
        let fits = match mode {
            Mode::Bits => width < lane_bits || width == lane_bits && !based,
            Mode::Steps | Mode::Patched { .. } => width < lane_bits,
            Mode::Digits { .. } => lane_bits == 8,
        };
        if !fits || !is_width(width) {
            return Err(PakError::invalid(
                "a column can't start with this",
                Some(header.into()),
            ));
        }

        let base = match (based, kind.signed) {
            (false, _) => 0,
            (true, false) => reader.unsigned()?,
            (true, true) => reader.signed()? as u64,
        };
        let above = base.wrapping_sub(kind.lowest());
        if above > kind.span {
            return Err(kind.refuse(base));
        }

        let unused = 64 - lane_bits;
        let mut step = 0;
        match &mut mode {
            Mode::Bits | Mode::Digits { .. } => {}
            Mode::Steps => {
                step = reader.signed()?;
                if step << unused >> unused != step {
                    return Err(PakError::invalid("step out of range", Some(step as u64)));
                }
            }
            Mode::Patched { extra } => {
                *extra = reader.byte()?;
                if *extra >= 64 {
                    return Err(PakError::invalid(
                        "a patch can't have this many bits",
                        Some((*extra).into()),
                    ));
                }
            }
        }

        let bytes = reader.rest;
        let size = mode.bytes(width, rows).ok_or(PakReason::Truncated)?;
        let last = reader.take(size)?.last().copied().unwrap_or(0);
        let (highest, spare) = match mode {
            Mode::Bits | Mode::Steps | Mode::Patched { .. } => {
                let used = rows % 8 * width as usize % 8;
                let spare = if used == 0 { 0 } else { last >> used };
                (u64::MAX.checked_shr(64 - width).unwrap_or(0), spare)
            }
            Mode::Digits { radix, .. } => (u64::from(radix) - 1, 0),
        };
        if spare != 0 {
            return Err(PakError::invalid("unused bits aren't zero", None));
        }

        let whole = kind.span == u64::MAX >> unused;
        (self.most, self.loose) = match mode {
            // These can wrap around, that's how they go below 0.
            Mode::Steps | Mode::Patched { .. } => (kind.span, !whole),
            Mode::Bits if width == lane_bits => (kind.span, !whole),
            Mode::Bits | Mode::Digits { .. } => (kind.span - above, kind.span - above < highest),
        };
        self.bytes = bytes;
        self.mode = mode;
        self.width = width;
        self.base = base.wrapping_sub(step as u64);
        self.step = step as u64;

        if let Mode::Patched { extra } = mode {
            let mut patches = Patches {
                bytes: reader.slice()?,
                extra,
                left: rows,
                ..Patches::default()
            };
            patches.next(0)?;
            self.patches = Some(Box::new(patches));
        }
        Ok(())
    }

    fn raw(&self, count: usize) -> Option<&'a [u8]> {
        let raw = self.mode == Mode::Bits && self.width == 8 * u32::from(self.kind.bytes);
        if !raw {
            return None;
        }
        self.bytes.get(..count.checked_mul(self.kind.units())?)
    }

    pub fn take_raw(&mut self, rows: usize) -> Option<&'a [u8]> {
        if rows == 0 || self.kind.bytes != 1 || self.loose {
            return None;
        }
        let bytes = self.raw(rows)?;
        self.bytes = self.bytes.get(rows..).unwrap_or_default();
        Some(bytes)
    }

    fn single_bits(&self, count: usize) -> Option<&'a [u8]> {
        if self.mode != Mode::Bits || self.width != 1 || self.base != 0 {
            return None;
        }
        self.bytes.get(..count.div_ceil(8))
    }

    pub fn block(&mut self, units: &mut [Unit], rows: usize) -> Result<(), PakError> {
        match self.kind.bytes {
            1 => self.fill::<u8>(&mut bytemuck::cast_slice_mut(units)[..rows]),
            2 => self.fill::<u16>(&mut bytemuck::cast_slice_mut(units)[..rows]),
            4 => self.fill::<u32>(&mut bytemuck::cast_slice_mut(units)[..rows]),
            _ => self.fill::<u64>(&mut bytemuck::cast_slice_mut(units)[..rows]),
        }
    }

    fn numbers<N: Number>(&mut self, values: &mut [N]) -> Result<(), PakError> {
        if let Some(lanes) = N::lanes_mut(values) {
            return self.fill(lanes);
        }

        let mut lanes = [<N::Lane as Lane>::ZERO; 4 * BLOCK];
        let (blocks, last) = values.as_chunks_mut::<{ 4 * BLOCK }>();
        for block in blocks {
            self.fill(&mut lanes)?;
            for (value, lane) in block.iter_mut().zip(lanes) {
                *value = N::of_lane(lane).ok_or_else(|| N::refuse(lane))?;
            }
        }

        self.fill(&mut lanes[..last.len()])?;
        for (value, lane) in last.iter_mut().zip(lanes) {
            *value = N::of_lane(lane).ok_or_else(|| N::refuse(lane))?;
        }
        Ok(())
    }

    /// The length of `values` has to be a multiple of 64, besides in the last call.
    #[inline(never)]
    pub fn fill<L: Lane>(&mut self, values: &mut [L]) -> Result<(), PakError> {
        let base = L::narrow(self.base);
        match self.mode {
            Mode::Bits => {
                self.bits(values, base);
                self.done = self.width == 0;
            }
            Mode::Digits { .. } if L::BITS > 8 => {}
            Mode::Digits { radix: 3, each: _ } => self.digits(values, base, &FIVES)?,
            Mode::Digits { .. } => self.digits(values, base, &THREES)?,
            Mode::Steps => {
                self.bits(values, L::narrow(self.step));

                let mut sum = base;
                for value in &mut *values {
                    sum = sum.plus(*value);
                    *value = sum;
                }
                self.base = sum.wide();
            }
            Mode::Patched { extra: _ } => {
                self.bits(values, base);
                if let Some(patches) = &mut self.patches {
                    patches.apply(values, self.width)?;
                }
            }
        }

        if !self.loose {
            return Ok(());
        }
        let from = match self.mode {
            Mode::Bits | Mode::Digits { .. } => self.base,
            Mode::Steps | Mode::Patched { .. } => 0,
        };
        let mut highest = L::ZERO;
        for value in values {
            highest = highest.max(value.minus(L::narrow(from)));
        }
        if highest.wide() > self.most {
            return Err(self.kind.refuse(from.wrapping_add(highest.wide())));
        }
        Ok(())
    }

    #[inline(never)]
    fn bits<L: Lane>(&mut self, values: &mut [L], base: L) {
        let used = values.len() / 8 * self.width as usize;
        match self.width {
            0 => values.fill(base),
            _ if self.width == L::BITS && base == L::ZERO => read_raw(self.bytes, values),
            _ if values.len() < FEW => read_few(self.bytes, self.width, values, base),
            1..=8 => unpack::<L, u8>(self.bytes, self.width, values, base),
            9..=16 if L::BITS > 8 => unpack::<L, u16>(self.bytes, self.width, values, base),
            17..=32 if L::BITS > 16 => unpack::<L, u32>(self.bytes, self.width, values, base),
            _ if L::BITS > 32 => unpack::<L, u64>(self.bytes, self.width, values, base),
            _ => {}
        }
        self.bytes = self.bytes.get(used..).unwrap_or_default();
    }

    #[inline(never)]
    fn digits<L: Lane, const EACH: usize>(
        &mut self,
        values: &mut [L],
        base: L,
        table: &[[u8; EACH]],
    ) -> Result<(), PakError> {
        for values in values.chunks_mut(BLOCK) {
            let used = values.len().div_ceil(EACH);
            let (bytes, rest) = self
                .bytes
                .split_at_checked(used)
                .ok_or(PakReason::Truncated)?;
            self.bytes = rest;

            let mut digits = [0; BLOCK + 8];
            for (digits, &byte) in digits.as_chunks_mut().0.iter_mut().zip(bytes) {
                let Some(each) = table.get(usize::from(byte)) else {
                    return Err(PakError::invalid(
                        "a byte like this can't be in a column",
                        Some(byte.into()),
                    ));
                };
                *digits = *each;
            }
            if digits[values.len()..].iter().any(|&digit| digit != 0) {
                return Err(PakError::invalid("unused bits aren't zero", None));
            }
            for (value, digit) in values.iter_mut().zip(digits) {
                *value = L::narrow(digit.into()).plus(base);
            }
        }
        Ok(())
    }

    fn blocks(&self, rows: usize, mut each: impl FnMut(&[u32])) -> Result<(), PakError> {
        let mut column = self.clone();
        let mut values = [0; BLOCK];
        let mut left = rows;

        while left > 0 {
            let now = left.min(BLOCK);
            left -= now;

            if self.kind.bytes == 1 {
                let mut bytes = [0_u8; BLOCK];
                column.fill(&mut bytes[..now])?;
                values = bytes.map(u32::from);
            } else {
                column.fill(&mut values[..now])?;
            }
            each(&values[..now]);
        }
        Ok(())
    }

    pub fn sum(&self, rows: usize) -> Result<usize, PakError> {
        let mut sum = 0_u64;
        if self.width == 0 && self.mode == Mode::Bits {
            sum = self.base.saturating_mul(rows as u64);
        } else {
            self.blocks(rows, |lengths| {
                let block: u64 = lengths.iter().map(|&length| u64::from(length)).sum();
                sum = sum.saturating_add(block);
            })?;
        }

        length(sum)
    }

    pub fn count(&self, rows: usize, counts: &mut [usize]) -> Result<(), PakError> {
        if self.width == 0 && self.mode == Mode::Bits {
            if let Some(count) = counts.get_mut(self.base as usize) {
                *count = rows;
            }
            return Ok(());
        }

        if let [zeros, ones] = counts {
            *ones = self.sum(rows)?;
            *zeros = rows - *ones;
            return Ok(());
        }
        self.blocks(rows, |tags| {
            for &tag in tags {
                if let Some(count) = counts.get_mut(tag as usize) {
                    *count += 1;
                }
            }
        })
    }
}

impl Patches<'_> {
    #[cfg(feature = "std")]
    pub fn count(&self) -> usize {
        let later = self.bytes.iter().filter(|&&byte| byte < 0x80).count();
        later + usize::from(self.ahead != usize::MAX)
    }

    #[cfg_attr(fast, inline(always))]
    fn apply<L: Lane>(&mut self, values: &mut [L], width: u32) -> Result<(), PakError> {
        while let Some(value) = values.get_mut(self.ahead) {
            if self.missing > L::MAX.wide() >> width {
                return Err(PakError::invalid("number out of range", None));
            }

            // With width 0 `missing` is the xor with the base, see `above` in plan.rs.
            *value = if width == 0 {
                value.flip(L::narrow(self.missing))
            } else {
                value.plus(L::narrow(self.missing << width))
            };
            self.next(self.ahead + 1)?;
        }

        self.ahead -= values.len();
        self.left -= values.len();
        Ok(())
    }

    fn next(&mut self, from: usize) -> Result<(), PakError> {
        if self.bytes.is_empty() {
            self.ahead = usize::MAX;
            return Ok(());
        }

        let patch = read_varint(&mut self.bytes)?;
        let skipped = usize::try_from(patch >> self.extra).unwrap_or(usize::MAX);
        self.missing = (patch & !(u64::MAX << self.extra)) + 1;
        self.ahead = from.saturating_add(skipped);

        if self.ahead >= self.left {
            return Err(PakError::invalid(
                "a patch for a row that isn't there",
                Some(self.ahead as u64),
            ));
        }
        Ok(())
    }
}
#[cfg(feature = "zeroize")]
impl Drop for Patches<'_> {
    fn drop(&mut self) {
        self.missing.zeroize();
    }
}

fn read_few<L: Lane>(bytes: &[u8], width: u32, values: &mut [L], base: L) {
    let mut end = [0; FEW * 8];
    let used = (values.len() * width as usize).div_ceil(8);
    let mut bytes = bytes;
    if bytes.len() < used + 8 {
        if let (Some(end), Some(bytes)) = (end.get_mut(..used), bytes.get(..used)) {
            end.copy_from_slice(bytes);
        }
        bytes = &end;
    }

    let mask = u64::MAX >> (64 - width);
    let mut bit = 0;
    for value in values {
        *value = L::narrow(load(bytes, bit / 8) >> (bit % 8) & mask).plus(base);
        bit += width as usize;
    }
}

#[inline(never)]
fn unpack<L: Lane, S: Lane>(bytes: &[u8], width: u32, values: &mut [L], base: L) {
    let mut bytes = bytes;
    let mut values = values;

    if S::BITS == L::BITS {
        let full = values.len() / 8 * 8;
        let (now, later) = mem::take(&mut values).split_at_mut(full);
        S::unpack(
            bytes,
            width,
            S::narrow(base.wide()),
            bytemuck::cast_slice_mut::<L, S>(now).as_chunks_mut().0,
        );

        bytes = &bytes[full / 8 * width as usize..];
        values = later;
    }

    let (blocks, last) = values.as_chunks_mut::<BLOCK>();
    for block in blocks {
        let mut small = [S::ZERO; BLOCK];
        S::unpack(bytes, width, S::ZERO, small.as_chunks_mut().0);
        *block = array::from_fn(|index| L::narrow(small[index].wide()).plus(base));
        bytes = &bytes[BLOCK / 8 * width as usize..];
    }

    if !last.is_empty() {
        let mut small = [S::ZERO; BLOCK];
        S::unpack(
            bytes,
            width,
            S::ZERO,
            &mut small.as_chunks_mut().0[..last.len().div_ceil(8)],
        );
        for (value, small) in last.iter_mut().zip(small) {
            *value = L::narrow(small.wide()).plus(base);
        }
    }
}
