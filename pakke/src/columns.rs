use super::{Pak, PakError, PakReason, Reader, Writer, decode::reserve, fixed};
use alloc::vec::Vec;

const MIN_ROWS: usize = 16;

#[derive(Clone, Copy)]
pub struct Layout {
    pub numbers: usize,
    pub packed: bool,
    pub(super) list: bool,
    pub(super) fixed: Option<fixed::Row>,
    pub(super) byte: bool,
    pub(super) text: bool,
}
impl Layout {
    pub const PLAIN: Self = Self {
        numbers: 0,
        packed: false,
        list: false,
        fixed: None,
        byte: false,
        text: false,
    };
    pub const NUMBER: Self = Self {
        numbers: 1,
        packed: true,
        ..Self::PLAIN
    };
    pub const BITS: Self = Self {
        numbers: 0,
        packed: true,
        ..Self::PLAIN
    };

    pub const fn structure<T: Pak>(fields: &[Self]) -> Self {
        Self {
            list: fields.len() == 1 && fields[0].list,
            fixed: fixed::Row::structure::<T>(fields),
            ..Self::fields(fields)
        }
    }

    pub const fn fields(fields: &[Self]) -> Self {
        let mut layout = Self::PLAIN;
        let mut binary = false;
        let mut index = 0;
        while index < fields.len() {
            layout.numbers += fields[index].numbers;
            layout.packed |= fields[index].packed;
            layout.text |= fields[index].text;
            binary |= !fields[index].packed && !fields[index].list;
            index += 1;
        }
        layout.text &= !binary;
        layout
    }
}

pub fn fits<T: Pak>(rows: usize) -> bool {
    T::ROW.packed && rows >= MIN_ROWS
}

#[derive(Default, Clone, Copy)]
struct Stats {
    first: u64,
    last: u64,
    raw: u64,
    deltas: u64,
    count: usize,
    bytes: usize,
}

#[derive(Default)]
pub struct Survey<'a> {
    stats: &'a mut [Stats],
    pub index: usize,
    bits: u64,
    bytes: usize,
    plain_tags: usize,
    pub hint: usize,
}
impl Survey<'_> {
    #[inline(always)]
    pub fn bits(&mut self, width: u32) {
        self.bits += u64::from(width);
        self.plain_tags += 1;
    }

    #[inline]
    pub fn bytes(&mut self, size: usize) {
        self.bytes = self.bytes.saturating_add(size);
    }

    #[inline(always)]
    pub fn number(&mut self, value: u64, bytes: usize) {
        let stats = &mut self.stats[self.index];
        self.index += 1;

        if stats.count == 0 {
            stats.first = value;
        } else {
            stats.deltas |= difference(value, stats.last);
        }

        stats.raw |= value;
        stats.last = value;
        stats.count += 1;
        stats.bytes += bytes;
    }
}

#[inline]
pub fn length(value: u64) -> usize {
    if value < 128 {
        return 1;
    }

    if value < 16384 {
        return 2;
    }

    ((64 - value.leading_zeros()) as usize).div_ceil(7)
}

#[inline]
pub fn difference(value: u64, previous: u64) -> u64 {
    let delta = value.wrapping_sub(previous) as i64;
    ((delta << 1) ^ (delta >> 63)) as u64
}

const MAX_WIDTH: u32 = 56;
const DELTA: u8 = 64;

#[derive(Default, Clone, Copy)]
struct Column {
    previous: u64,
    width: u32,
    delta: bool,
}
impl Stats {
    fn plan(&self) -> Column {
        let raw = 64 - (self.raw | 1).leading_zeros();
        let delta = 64 - self.deltas.leading_zeros();
        let plain = self.bytes as u64 * 8;
        let direct = self.count as u64 * u64::from(raw);
        let differences = self.count as u64 * u64::from(delta) + length(self.first) as u64 * 8;

        if delta <= MAX_WIDTH && differences < direct.min(plain) {
            Column {
                previous: self.first,
                width: delta,
                delta: true,
            }
        } else if raw <= MAX_WIDTH && direct <= plain && self.count != 0 {
            Column {
                previous: 0,
                width: raw,
                delta: false,
            }
        } else {
            Column::default()
        }
    }
}

#[derive(Default)]
pub struct Pack<'a> {
    pub(super) fixed: &'a mut [u8],
    columns: &'a mut [Column],
    pub index: usize,
    offset: usize,
    word: u64,
    used: u32,
}
impl Pack<'_> {
    #[inline(always)]
    pub fn number(&mut self, writer: &mut Writer, value: u64) -> bool {
        let column = &mut self.columns[self.index];
        self.index += 1;
        if column.width == 0 {
            return column.delta;
        }

        let bits = if column.delta {
            let bits = difference(value, column.previous);
            column.previous = value;
            bits
        } else {
            value
        };

        let width = column.width;
        self.bits(writer, bits, width);
        true
    }

    #[inline(always)]
    pub fn bits(&mut self, writer: &mut Writer, value: u64, width: u32) {
        self.word |= value << self.used;
        self.used += width;

        if self.used >= 64 {
            writer.bytes[self.offset..self.offset + 8].copy_from_slice(&self.word.to_le_bytes());
            self.offset += 8;
            self.used -= 64;
            self.word = value >> (width - self.used);
        }
    }
}

#[derive(Default)]
pub struct Unpack<'a> {
    pub(super) fixed: &'a [u8],
    text: &'a str,
    columns: &'a mut [Column],
    pub index: usize,
    stream: Bits<'a>,
}

#[derive(Default)]
struct Bits<'a> {
    bytes: &'a [u8],
    bit: u64,
}
impl Unpack<'_> {
    #[inline]
    pub fn text<'a>(&'a mut self, bytes: &'a [u8]) -> Result<&'a str, PakError> {
        if self.text.as_ptr() == bytes.as_ptr()
            && let Some((value, rest)) = self.text.split_at_checked(bytes.len())
        {
            self.text = rest;
            return Ok(value);
        }

        Ok(core::str::from_utf8(bytes)?)
    }

    #[inline(always)]
    pub fn number(&mut self) -> Result<Option<u64>, PakError> {
        let column = &mut self.columns[self.index];
        self.index += 1;
        if column.width == 0 {
            return Ok(column.delta.then_some(column.previous));
        }

        let bits = self.stream.read(column.width)?;
        if !column.delta {
            return Ok(Some(bits));
        }

        let delta = (bits >> 1) ^ 0u64.wrapping_sub(bits & 1);
        column.previous = column.previous.wrapping_add(delta);
        Ok(Some(column.previous))
    }

    #[inline(always)]
    pub fn bits(&mut self, width: u32) -> Result<u64, PakError> {
        self.stream.read(width)
    }
}

impl Bits<'_> {
    #[inline(always)]
    fn read(&mut self, width: u32) -> Result<u64, PakError> {
        let start = (self.bit / 8) as usize;
        let shift = self.bit % 8;
        let word = match self
            .bytes
            .get(start..start + 8)
            .and_then(<[u8]>::first_chunk)
        {
            Some(bytes) => u64::from_le_bytes(*bytes),
            None => Self::tail(self.bytes, start, shift + u64::from(width))?,
        };

        self.bit += u64::from(width);
        Ok((word >> shift) & ((1 << width) - 1))
    }

    #[inline(never)]
    fn tail(input: &[u8], start: usize, bits: u64) -> Result<u64, PakError> {
        let left = (input.len() - start) as u64 * 8;
        if bits > left {
            return Err(PakReason::Truncated.into());
        }

        let word = match input.last_chunk() {
            Some(bytes) => u64::from_le_bytes(*bytes),
            None => {
                let mut bytes = [0; 8];
                bytes[8 - input.len()..].copy_from_slice(input);
                u64::from_le_bytes(bytes)
            }
        };

        Ok(word >> (64 - left))
    }

    fn finish(self) -> Result<(), PakError> {
        let end = self.bit.div_ceil(8) as usize;
        let used = self.bit % 8;
        if self.bytes.len() != end || used != 0 && self.bytes[end - 1] >> used != 0 {
            return Err(PakReason::NonzeroPadding.into());
        }

        Ok(())
    }
}

const LOCAL: usize = 16;
const COLUMN_MEMORY: usize = 16;

fn scratch<'a, T: Default + Clone>(
    local: &'a mut [T; LOCAL],
    extra: &'a mut Vec<T>,
    count: usize,
) -> Result<&'a mut [T], PakError> {
    if count <= LOCAL {
        return Ok(&mut local[..count]);
    }

    *extra = reserve(count)?;
    extra.resize(count, T::default());
    Ok(extra)
}

pub fn encode<T: Pak>(rows: &[T], writer: &mut Writer) -> Result<(), PakError> {
    if writer.plain {
        return plain(rows, writer);
    }

    let count = T::ROW.numbers;
    let mut local = [Stats::default(); LOCAL];
    let mut extra = Vec::new();
    let mut survey = Survey {
        stats: scratch(&mut local, &mut extra, count)?,
        ..Survey::default()
    };
    for row in rows {
        survey.index = 0;
        row.survey_row(&mut survey);
    }

    let mut local = [Column::default(); LOCAL];
    let mut extra = Vec::new();
    let columns = scratch(&mut local, &mut extra, count)?;

    let hint = survey.hint.min(32 << 10) + survey.bytes.min(8 << 20);
    let mut bits = survey.bits;
    let mut size = length(rows.len() as u64);
    let mut plain_size = size + 1 + survey.plain_tags;
    for (stats, column) in survey.stats.iter().zip(columns.iter_mut()) {
        *column = stats.plan();
        plain_size += stats.bytes;
        size += 1;
        if column.delta {
            size += length(column.previous);
        } else if column.width == 0 {
            size += stats.bytes;
        }
        bits += stats.count as u64 * u64::from(column.width);
    }

    if bits == 0
        && let Some(column) = columns.iter_mut().find(|column| column.delta)
    {
        column.width = 1;
        bits = rows.len() as u64;
        if column.previous < 2 {
            column.delta = false;
            size -= 1;
        }
    }

    let packed = usize::try_from(bits.div_ceil(8))?;
    size += packed + length(packed as u64);

    if packed == 0 || size >= plain_size {
        reserve_block(writer, plain_size + hint);
        return plain(rows, writer);
    }

    if count > LOCAL {
        writer.charge(COLUMN_MEMORY * count);
    }
    reserve_block(writer, size + hint);
    writer.length(rows.len());
    writer.length(packed);
    for column in columns.iter() {
        writer
            .bytes
            .push(column.width as u8 | if column.delta { DELTA } else { 0 });
        if column.delta {
            writer.unsigned(column.previous);
        }
    }

    let mut pack = Pack {
        columns,
        offset: writer.position(),
        ..Pack::default()
    };
    let end = pack.offset + packed;
    writer.bytes.resize(end, 0);
    writer.write_elements(rows, |writer, row| {
        pack.index = 0;
        writer.nest::<T>(|writer| row.encode_row::<true>(writer, &mut pack))
    })?;

    writer.bytes[pack.offset..end].copy_from_slice(&pack.word.to_le_bytes()[..end - pack.offset]);
    Ok(())
}

fn reserve_block(writer: &mut Writer, count: usize) {
    let spare = writer.bytes.capacity() - writer.bytes.len();
    if spare < count {
        writer.bytes.reserve(count + spare);
    }
}

fn plain<T: Pak>(rows: &[T], writer: &mut Writer) -> Result<(), PakError> {
    writer.length(rows.len());
    writer.length(0);
    writer.write_elements(rows, |writer, row| {
        writer.nest::<T>(|writer| row.encode_data(writer))
    })
}

pub fn decode<T: Pak>(reader: &mut Reader<'_>, rows: usize) -> Result<Vec<T>, PakError> {
    let length = reader.length()?;
    if length == 0 {
        if rows > reader.rest.len() {
            return Err(PakReason::Truncated.into());
        }

        return reader.read_elements(rows, |reader| reader.nest::<T, _>(T::decode_data));
    }

    const { assert!(size_of::<Column>() <= COLUMN_MEMORY) }
    let count = T::ROW.numbers;
    if count > LOCAL {
        reader.charge(COLUMN_MEMORY * count)?;
    }

    let mut local = [Column::default(); LOCAL];
    let mut extra = Vec::new();
    let columns = scratch(&mut local, &mut extra, count)?;

    for column in columns.iter_mut() {
        let tag = reader.byte()?;
        let width = u32::from(tag & !DELTA);
        let delta = tag & DELTA != 0;
        if width > MAX_WIDTH {
            return Err(PakReason::InvalidColumn.into());
        }

        let previous = if delta { reader.unsigned()? } else { 0 };
        *column = Column {
            previous,
            width,
            delta,
        };
    }

    let rest = reader.rest;
    let packed = reader.take(length)?;

    // Bound the lookahead by this list so a run of short lists cannot rescan the whole message.
    let text = if T::ROW.text {
        let count = reader.rest.len().min(packed.len().saturating_mul(16));
        core::str::from_utf8(&reader.rest[..count]).unwrap_or_default()
    } else {
        ""
    };

    let start = reader.rest.len();
    let mut bit = 0;
    let values = reader.read_elements(rows, |reader| {
        let mut unpack = Unpack {
            columns,
            index: 0,
            stream: Bits { bytes: rest, bit },
            fixed: &[],
            text: if T::ROW.text {
                text.get(start - reader.rest.len()..).unwrap_or_default()
            } else {
                ""
            },
        };
        let row = reader.nest::<T, _>(|reader| T::decode_row::<true>(reader, &mut unpack))?;
        bit = unpack.stream.bit;
        Ok(row)
    })?;

    Bits { bytes: packed, bit }.finish()?;
    Ok(values)
}
