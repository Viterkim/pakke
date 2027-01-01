use super::{
    APART, BASE, BLOCK, FIVE, Kind, Lane, Mode, PATCH, REPEATS, SCALED, STEP, THREE, Unit, VARINTS,
    inside::{MAX_DIFFERENT, divide, index_kind},
    length,
    pack::{FIVES, THREES, load, read_raw, round},
    plan::MIN_PACK_ROWS,
    varints,
};
use crate::{Encode, Fill, Guard, Number, PakError, PakReason, Reader, read_varint};
use alloc::{boxed::Box, vec::Vec};
use core::array;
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
    // Keep the following bytes for bit columns so `load` can read 8 at a time.
    bytes: &'a [u8],
    pub kind: Kind,
    pub mode: Mode,
    pub width: u32,
    pub base: u64,
    pub step: u64,
    check_range: bool,
    max_offset: u64,
    pub done: bool,
    pub unit: usize,
    pub patches: Option<Box<Patches<'a>>>,
    pub inside: Option<Box<Inside<'a>>>,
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
            check_range: false,
            max_offset: kind.span,
            done: false,
            unit,
            patches: None,
            inside: None,
        }
    }

    pub fn open(&mut self, reader: &mut Reader<'a>, rows: usize) -> Result<(), PakError> {
        match reader.rest.first() {
            Some(&SCALED) if self.kind.is_float => {
                reader.byte()?;
                self.open_scaled(reader, rows)
            }
            Some(&REPEATS) => {
                reader.byte()?;
                self.open_repeats(reader, rows)
            }
            _ => self.open_plain(reader, rows),
        }
    }

    fn open_scaled(&mut self, reader: &mut Reader<'a>, rows: usize) -> Result<(), PakError> {
        let divisor = reader.unsigned()?;
        if divisor == 0 {
            return Err(PakError::invalid("can't divide by 0", None));
        }

        let mut column = Self::new(Kind::signed(self.kind.bytes), 0);
        column.open_plain(reader, rows)?;
        self.mode = Mode::Scaled { divisor };
        self.patches = Some(Box::new(Patches::open(reader, APART, rows)?));
        self.inside = Some(Box::new(Inside {
            column,
            different: Vec::new(),
        }));
        Ok(())
    }

    fn open_repeats(&mut self, reader: &mut Reader<'a>, rows: usize) -> Result<(), PakError> {
        let count = reader.length()?;
        if count == 0 || count > MAX_DIFFERENT {
            return Err(PakError::invalid(
                "a column can repeat 1 to 256 values",
                Some(count as u64),
            ));
        }

        let mut inside = Box::new(Inside {
            column: Self::new(index_kind(count), 0),
            different: Vec::with_capacity(count),
        });
        let mut values = Self::new(self.kind, 0);
        values.open_plain(reader, count)?;
        inside.different.resize(count, 0);
        values.wide(&mut inside.different)?;

        inside.column.open_plain(reader, rows)?;
        self.mode = Mode::Repeats;
        self.inside = Some(inside);
        Ok(())
    }

    fn open_plain(&mut self, reader: &mut Reader<'a>, rows: usize) -> Result<(), PakError> {
        let kind = self.kind;
        let header = reader.byte()?;
        let (mut mode, width, has_base) = match header {
            0..BASE => (Mode::Bits, header, false),
            VARINTS if kind.rows_size(rows).is_none() => (Mode::Varints, 0, false),
            BASE..STEP => (Mode::Bits, header - BASE, true),
            STEP..FIVE => (Mode::Steps, header - STEP, true),
            FIVE..THREE => (Mode::FIVE, 0, header != FIVE),
            THREE..PATCH => (Mode::THREE, 0, header != THREE),
            PATCH.. => (Mode::Patched { extra: 0 }, header - PATCH, true),
        };

        let width = u32::from(width);
        let lane_bits = 8 * u32::from(kind.bytes);
        let fits = match mode {
            Mode::Bits => width < lane_bits || width == lane_bits && !has_base,
            Mode::Steps | Mode::Patched { .. } => width < lane_bits,
            Mode::Digits { .. } => lane_bits == 8,
            Mode::Varints | Mode::Scaled { .. } | Mode::Repeats => true,
        };
        if !fits || round(width) != width {
            return Err(PakError::invalid(
                "invalid column header",
                Some(header.into()),
            ));
        }

        let base = match (has_base, kind.signed) {
            (false, _) => 0,
            (true, false) => reader.unsigned()?,
            (true, true) => reader.signed()? as u64,
        };
        let base_offset = base.wrapping_sub(kind.lowest());
        if base_offset > kind.span {
            return Err(kind.refuse(base));
        }

        let unused = 64 - lane_bits;
        let mut step = 0;
        match &mut mode {
            Mode::Bits
            | Mode::Digits { .. }
            | Mode::Varints
            | Mode::Scaled { .. }
            | Mode::Repeats => {}
            Mode::Steps => {
                step = reader.signed()?;
                if step << unused >> unused != step {
                    return Err(PakError::invalid("step out of range", Some(step as u64)));
                }
            }
            Mode::Patched { extra } => {
                *extra = reader.byte()?;
                if *extra > APART {
                    return Err(PakError::invalid(
                        "patch bit count exceeds the limit",
                        Some((*extra).into()),
                    ));
                }
            }
        }

        let size = match mode {
            Mode::Varints => reader.length()?,
            _ => mode.bytes(width, rows).ok_or(PakReason::Truncated)?,
        };
        let mut bytes = reader.rest;
        let column = reader.take(size)?;
        let last = column.last().copied().unwrap_or(0);
        if mode == Mode::Varints {
            let ends = column.iter().filter(|&&byte| byte < 0x80).count();
            if ends != rows || last >= 0x80 {
                return Err(PakError::invalid(
                    "expected one complete varint per row",
                    Some(ends as u64),
                ));
            }
            bytes = column;
        }
        let (highest, spare) = match mode {
            Mode::Bits | Mode::Steps | Mode::Patched { .. } => {
                let used = rows % 8 * width as usize % 8;
                let spare = if used == 0 { 0 } else { last >> used };
                (u64::MAX.checked_shr(64 - width).unwrap_or(0), spare)
            }
            Mode::Digits { radix, .. } => (u64::from(radix) - 1, 0),
            Mode::Varints | Mode::Scaled { .. } | Mode::Repeats => (0, 0),
        };
        if spare != 0 {
            return Err(PakError::invalid("unused bits aren't zero", None));
        }

        let restricted = kind.span != u64::MAX >> unused;
        (self.max_offset, self.check_range) = match mode {
            Mode::Steps
            | Mode::Patched { .. }
            | Mode::Varints
            | Mode::Scaled { .. }
            | Mode::Repeats => (kind.span, restricted),
            Mode::Bits if width == lane_bits => (kind.span, restricted),
            Mode::Bits | Mode::Digits { .. } => {
                let max_offset = kind.span - base_offset;
                (max_offset, max_offset < highest)
            }
        };

        self.bytes = bytes;
        self.mode = mode;
        self.width = width;
        self.base = base.wrapping_sub(step as u64);
        self.step = step as u64;

        if let Mode::Patched { extra } = mode {
            self.patches = Some(Box::new(Patches::open(reader, extra, rows)?));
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
        if rows == 0 || self.kind.bytes != 1 || self.check_range {
            return None;
        }
        let bytes = self.raw(rows)?;
        self.bytes = &self.bytes[rows..];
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

    pub fn wide(&mut self, values: &mut [u64]) -> Result<(), PakError> {
        for values in values.chunks_mut(BLOCK) {
            let mut units: [Unit; 8] = [[0; 8]; 8];
            self.block(&mut units[..self.kind.units()], values.len())?;

            for (row, value) in values.iter_mut().enumerate() {
                *value = match self.kind.bytes {
                    1 => bytemuck::cast_slice::<Unit, u8>(&units)[row].into(),
                    2 => bytemuck::cast_slice::<Unit, u16>(&units)[row].into(),
                    4 => bytemuck::cast_slice::<Unit, u32>(&units)[row].into(),
                    _ => units.as_flattened()[row],
                };
            }
        }
        Ok(())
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

    /// Pass a multiple of 64 values except on the last call.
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
            Mode::Varints => varints::read(&mut self.bytes, self.kind.signed, values)?,
            Mode::Scaled { divisor } => {
                if let Some(inside) = &mut self.inside {
                    inside.column.fill(values)?;
                }
                divide(values, divisor);
                if let Some(patches) = &mut self.patches {
                    patches.apply(values, 0)?;
                }
            }
            Mode::Repeats => {
                if let Some(inside) = &mut self.inside {
                    inside.pick(values)?;
                }
            }
        }

        if !self.check_range {
            return Ok(());
        }
        let from = match self.mode {
            Mode::Bits | Mode::Digits { .. } => self.base,
            Mode::Steps
            | Mode::Patched { .. }
            | Mode::Varints
            | Mode::Scaled { .. }
            | Mode::Repeats => 0,
        };
        let mut highest = L::ZERO;
        for value in values {
            highest = highest.max(value.minus(L::narrow(from)));
        }
        if highest.wide() > self.max_offset {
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
            _ if values.len() < MIN_PACK_ROWS => read_scalar(self.bytes, self.width, values, base),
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
            let bytes = self.bytes.split_off(..used).ok_or(PakReason::Truncated)?;

            let mut digits = [0; BLOCK + 8];
            for (digits, &byte) in digits.as_chunks_mut().0.iter_mut().zip(bytes) {
                let Some(each) = table.get(usize::from(byte)) else {
                    return Err(PakError::invalid(
                        "invalid byte in packed digits",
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

    fn blocks(&self, mut rows: usize, mut each: impl FnMut(&[u32])) -> Result<(), PakError> {
        let mut column = self.clone();
        let mut values = [0; BLOCK];

        while rows > 0 {
            let count = rows.min(BLOCK);
            rows -= count;

            if self.kind.bytes == 1 {
                let mut bytes = [0_u8; BLOCK];
                column.fill(&mut bytes[..count])?;
                values = bytes.map(u32::from);
            } else {
                column.fill(&mut values[..count])?;
            }
            each(&values[..count]);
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

/// Whole numbers to divide, or an index into `different` per row.
#[derive(Clone)]
pub struct Inside<'a> {
    pub column: Column<'a>,
    pub different: Vec<u64>,
}
impl Inside<'_> {
    #[inline(never)]
    fn pick<L: Lane>(&mut self, values: &mut [L]) -> Result<(), PakError> {
        for values in values.chunks_mut(BLOCK) {
            let mut indexes = [0_u8; BLOCK];
            let indexes = &mut indexes[..values.len()];
            self.column.fill(indexes)?;

            for (value, &index) in values.iter_mut().zip(&*indexes) {
                let different = self
                    .different
                    .get(usize::from(index))
                    .ok_or_else(|| self.column.kind.refuse(index.into()))?;
                *value = L::narrow(*different);
            }
        }
        Ok(())
    }
}
#[cfg(feature = "zeroize")]
impl Drop for Inside<'_> {
    fn drop(&mut self) {
        self.different.zeroize();
        (self.column.base, self.column.step) = (0, 0);
    }
}

#[derive(Clone)]
pub struct Patches<'a> {
    bytes: &'a [u8],
    extra: u8,
    remaining_rows: usize,
    row: usize,
    high_bits: u64,
}
impl<'a> Patches<'a> {
    fn open(reader: &mut Reader<'a>, extra: u8, rows: usize) -> Result<Self, PakError> {
        let mut patches = Self {
            bytes: reader.slice()?,
            extra,
            remaining_rows: rows,
            row: 0,
            high_bits: 0,
        };
        patches.next(0)?;
        Ok(patches)
    }

    #[cfg(feature = "std")]
    pub fn count(&self) -> usize {
        let varints = self.bytes.iter().filter(|&&byte| byte < 0x80).count();
        let each = if self.extra == APART { 2 } else { 1 };
        varints / each + usize::from(self.row != usize::MAX)
    }

    #[cfg_attr(fast, inline(always))]
    fn apply<L: Lane>(&mut self, values: &mut [L], width: u32) -> Result<(), PakError> {
        while let Some(value) = values.get_mut(self.row) {
            if self.high_bits > L::MAX.wide() >> width {
                return Err(PakError::invalid("number out of range", None));
            }

            // Width 0 stores the XOR with the base, see `patch_bits` in plan.rs.
            *value = if width == 0 {
                value.flip(L::narrow(self.high_bits))
            } else {
                value.plus(L::narrow(self.high_bits << width))
            };
            self.next(self.row + 1)?;
        }

        self.row -= values.len();
        self.remaining_rows -= values.len();
        Ok(())
    }

    fn next(&mut self, from: usize) -> Result<(), PakError> {
        if self.bytes.is_empty() {
            self.row = usize::MAX;
            return Ok(());
        }

        let first = read_varint(&mut self.bytes)?;
        let (skipped, more) = match self.extra {
            APART => (first, read_varint(&mut self.bytes)?),
            extra => (first >> extra, first & !(u64::MAX << extra)),
        };
        let skipped = usize::try_from(skipped).unwrap_or(usize::MAX);
        self.high_bits = more
            .checked_add(1)
            .ok_or_else(|| PakError::invalid("number out of range", Some(more)))?;
        self.row = from.saturating_add(skipped);

        if self.row >= self.remaining_rows {
            return Err(PakError::invalid(
                "patch row index out of range",
                Some(self.row as u64),
            ));
        }
        Ok(())
    }
}
#[cfg(feature = "zeroize")]
impl Drop for Patches<'_> {
    fn drop(&mut self) {
        self.high_bits.zeroize();
    }
}

fn read_scalar<L: Lane>(bytes: &[u8], width: u32, values: &mut [L], base: L) {
    let mut end = [0; MIN_PACK_ROWS * 8];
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
fn unpack<L: Lane, S: Lane>(mut bytes: &[u8], width: u32, mut values: &mut [L], base: L) {
    if S::BITS == L::BITS {
        let (groups, rest) = values.as_chunks_mut::<8>();
        S::unpack(
            bytes,
            width,
            S::narrow(base.wide()),
            bytemuck::cast_slice_mut(groups),
        );

        bytes = &bytes[groups.len() * width as usize..];
        values = rest;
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
