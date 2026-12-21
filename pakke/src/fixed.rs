use super::{
    Layout, MAX_DEPTH, Pack, Pak, PakError, Reader, Unpack, Writer, columns, decode::reserve,
    value_budget,
};
use alloc::vec::Vec;
use core::mem;

#[derive(Clone, Copy)]
pub struct Row {
    pub bytes: usize,
    depth: usize,
    values: usize,
    memory: usize,
    decoded: usize,
}
impl Row {
    const BYTE: Self = Self {
        depth: 0,
        values: 0,
        ..Self::float(1)
    };

    pub const fn float(bytes: usize) -> Self {
        Self {
            bytes,
            depth: 1,
            values: 1,
            memory: 0,
            decoded: 0,
        }
    }

    pub const fn array<T: Pak, const N: usize>() -> Option<Self> {
        let item = match T::ROW.fixed {
            Some(item) => item,
            None if T::ROW.byte => Self::BYTE,
            None => return None,
        };
        if N == 0 {
            return None;
        }

        Some(Self {
            bytes: item.bytes * N,
            depth: item.depth + 1,
            values: item.values * N + 1,
            memory: T::INLINE.saturating_add(item.memory).saturating_mul(N),
            decoded: size_of::<T>()
                .saturating_add(item.decoded)
                .saturating_mul(N),
        })
    }

    pub const fn structure<T: Pak>(fields: &[Layout]) -> Option<Self> {
        let mut row = Self {
            memory: T::INLINE,
            decoded: size_of::<T>(),
            ..Self::float(0)
        };
        let mut index = 0;
        while index < fields.len() {
            let Some(field) = fields[index].fixed else {
                return None;
            };

            row.bytes += field.bytes;
            row.memory = row.memory.saturating_add(field.memory);
            row.decoded = row.decoded.saturating_add(field.decoded);
            row.values += field.values;
            if field.depth >= row.depth {
                row.depth = field.depth + 1;
            }
            index += 1;
        }

        if row.bytes == 0 {
            return None;
        }
        Some(row)
    }

    #[inline]
    pub fn fits(self, depth: usize, values: usize, position: usize, count: usize) -> bool {
        depth + self.depth <= MAX_DEPTH
            && self.values <= value_budget(position).saturating_sub(values)
            && self.values <= self.bytes.saturating_mul(64)
            && count <= (usize::MAX - values) / self.values
    }

    #[inline]
    pub fn encode<T: Pak>(self, rows: &[T], writer: &mut Writer) -> Result<(), PakError> {
        writer.charge(self.memory.saturating_mul(rows.len()));
        writer.values.count += self.values * rows.len();

        let len = rows.len() * self.bytes;
        writer
            .bytes
            .reserve(columns::length(rows.len() as u64) + len);
        writer.length(rows.len());
        let start = writer.position();
        let mut bytes = mem::take(&mut writer.bytes);
        bytes.resize(start + len, 0);

        for (row, chunk) in rows.iter().zip(bytes[start..].chunks_exact_mut(self.bytes)) {
            let mut pack = Pack::default();
            pack.fixed = chunk;
            row.encode_row::<true>(writer, &mut pack)?;
        }

        writer.bytes = bytes;
        Ok(())
    }

    #[inline]
    pub fn decode<T: Pak>(self, reader: &mut Reader<'_>, count: usize) -> Result<Vec<T>, PakError> {
        reader.charge(self.decoded.saturating_mul(count))?;
        reader.values.count += self.values * count;

        let mut rows = reserve(count)?;
        for chunk in reader.take(count * self.bytes)?.chunks_exact(self.bytes) {
            // Without this check LLVM spills the row to the stack in case push has to grow the Vec.
            if rows.len() == rows.capacity() {
                return Err(super::PakReason::CountOverflow.into());
            }

            let mut unpack = Unpack::default();
            unpack.fixed = chunk;
            rows.push(T::decode_row::<true>(reader, &mut unpack)?);
        }

        Ok(rows)
    }
}

#[inline(always)]
pub fn pack<T: bytemuck::NoUninit, const N: usize>(
    values: &[T],
    pack: &mut Pack<'_>,
    bytes: impl Fn(T) -> [u8; N],
) {
    let end = pack.index + values.len() * N;
    let chunk = &mut pack.fixed[pack.index..end];
    pack.index = end;

    if cfg!(target_endian = "little") {
        chunk.copy_from_slice(bytemuck::cast_slice(values));
        return;
    }

    for (chunk, value) in chunk.as_chunks_mut().0.iter_mut().zip(values) {
        *chunk = bytes(*value);
    }
}

#[inline(always)]
pub fn unpack<T: bytemuck::Pod + Default, const S: usize, const N: usize, const M: usize>(
    unpack: &mut Unpack<'_>,
    value: impl Fn([u8; S]) -> T,
) -> Result<[[T; N]; M], PakError> {
    let Some((bytes, rest)) = unpack.fixed.split_at_checked(N * M * S) else {
        return Err(super::PakReason::Truncated.into());
    };
    unpack.fixed = rest;

    let mut array = [[T::default(); N]; M];
    let values = array.as_flattened_mut();
    if cfg!(target_endian = "little") {
        bytemuck::cast_slice_mut(values).copy_from_slice(bytes);
        return Ok(array);
    }

    for (slot, chunk) in values.iter_mut().zip(bytes.as_chunks().0) {
        *slot = value(*chunk);
    }

    Ok(array)
}

pub fn encode_slice<T: bytemuck::NoUninit, const N: usize>(
    values: &[T],
    writer: &mut Writer,
    bytes: impl Fn(&T) -> [u8; N],
) {
    writer.length(values.len() * N);

    if (cfg!(target_endian = "little") || N == 1)
        && let Ok(raw) = bytemuck::try_cast_slice(values)
    {
        writer.bytes.extend_from_slice(raw);
        return;
    }

    for value in values {
        writer.bytes.extend_from_slice(&bytes(value));
    }
}

pub fn decode_vec<T, const N: usize>(
    reader: &mut Reader<'_>,
    max: usize,
    value: impl Fn([u8; N]) -> T,
) -> Result<Vec<T>, PakError> {
    let (values, tail) = reader.slice()?.as_chunks::<N>();

    if !tail.is_empty() {
        return Err(PakError::from(super::PakReason::IncompleteFixed));
    }

    super::within(values.len(), max, "values")?;
    Ok(collect(values, value))
}

// Kept out of line so LLVM lowers this to memcpy, inlining it was about 20% slower on misaligned slices.
#[inline(never)]
fn collect<T, const N: usize>(values: &[[u8; N]], value: impl Fn([u8; N]) -> T) -> Vec<T> {
    values.iter().map(|bytes| value(*bytes)).collect()
}

pub fn encode_array<T: bytemuck::NoUninit + super::Pak, const N: usize>(
    values: &[T; N],
    writer: &mut Writer,
) -> Result<(), PakError> {
    if cfg!(target_endian = "little")
        && writer.depth < super::MAX_DEPTH
        && writer.values.count < super::value_budget(writer.bytes.len())
    {
        writer.bytes.extend_from_slice(bytemuck::cast_slice(values));
        writer.values.count += N;
        return Ok(());
    }

    values.iter().try_for_each(|value| writer.write(value))
}

pub fn decode_array<T: bytemuck::Pod + super::Pak + Default, const N: usize>(
    reader: &mut Reader<'_>,
) -> Result<[T; N], PakError> {
    if cfg!(target_endian = "little")
        && reader.depth < super::MAX_DEPTH
        && reader.values.count < super::value_budget(reader.total - reader.rest.len())
        && let Some((bytes, rest)) = reader.rest.split_at_checked(size_of::<[T; N]>())
    {
        let mut values = [T::default(); N];
        bytemuck::cast_slice_mut(&mut values).copy_from_slice(bytes);
        reader.rest = rest;
        reader.values.count += N;
        return Ok(values);
    }

    super::impls::copy_array(reader)
}
