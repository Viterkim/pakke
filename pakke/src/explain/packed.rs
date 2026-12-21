use crate::{PakError, PakReason, Reader};

#[derive(Clone, Copy)]
pub struct Column {
    pub width: u32,
    pub start: Option<u64>,
}
impl Column {
    pub fn read(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        let tag = reader.byte()?;
        let (width, start) = match tag {
            0..=56 => (tag, None),
            64..=120 => (tag - 64, Some(reader.unsigned()?)),
            _ => return Err(PakReason::InvalidColumn.into()),
        };

        Ok(Self {
            width: width.into(),
            start,
        })
    }
}

pub struct Packed<'a> {
    bytes: &'a [u8],
    bit: u64,
    columns: Vec<Column>,
    pub index: usize,
}
impl<'a> Packed<'a> {
    pub fn new(bytes: &'a [u8], columns: Vec<Column>) -> Self {
        Self {
            bytes,
            bit: 0,
            columns,
            index: 0,
        }
    }

    pub fn offset(&self) -> usize {
        (self.bit / 8) as usize
    }

    pub fn bits(&mut self, width: u32) -> Result<u64, PakError> {
        if width > 56 {
            return Err(PakReason::InvalidColumn.into());
        }

        let shift = self.bit % 8;
        let count = (shift + u64::from(width)).div_ceil(8) as usize;
        let bytes = self.bytes[self.offset()..]
            .get(..count)
            .ok_or(PakReason::Truncated)?;

        let mut word = [0; 8];
        word[..count].copy_from_slice(bytes);
        self.bit += u64::from(width);
        Ok((u64::from_le_bytes(word) >> shift) & ((1 << width) - 1))
    }

    pub fn number(&mut self) -> Result<Option<u64>, PakError> {
        let index = self.index;
        let column = *self.columns.get(index).ok_or(PakReason::InvalidColumn)?;
        self.index += 1;

        if column.width == 0 {
            return Ok(column.start);
        }

        let bits = self.bits(column.width)?;
        let Some(previous) = column.start else {
            return Ok(Some(bits));
        };

        let delta = (bits >> 1) ^ 0u64.wrapping_sub(bits & 1);
        let value = previous.wrapping_add(delta);
        self.columns[index].start = Some(value);
        Ok(Some(value))
    }

    pub fn finish(&self) -> Result<(), PakError> {
        let used = self.bit % 8;
        match &self.bytes[self.offset()..] {
            [] if used == 0 => Ok(()),
            [last] if used != 0 && last >> used == 0 => Ok(()),
            _ => Err(PakReason::NonzeroPadding.into()),
        }
    }
}
