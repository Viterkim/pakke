use super::Trace;
use crate::{MAX_DEPTH, PakError, PakReason, within};
use std::fmt::{Debug, Write};

impl Trace<'_> {
    pub fn raw(&mut self, ty: &str, array: Option<usize>, max: usize) -> Result<usize, PakError> {
        let width = match ty {
            "f32" => 4,
            "f64" => 8,
            _ => 1,
        };

        let length = match array {
            None => self.reader.length()?,
            Some(count) if ty == "bool" => count.div_ceil(8),
            Some(count) => {
                if width > 1 && count > 0 {
                    if self.reader.depth >= MAX_DEPTH {
                        return Err(PakReason::TooDeep { max: MAX_DEPTH }.into());
                    }

                    self.reader.values.enter(self.reader.position())?;
                    self.reader.values.count = self.reader.values.count.saturating_add(count - 1);
                }

                count.checked_mul(width).ok_or(PakReason::CountOverflow)?
            }
        };

        let bytes = self.reader.take(length)?;
        if !length.is_multiple_of(width) {
            return Err(PakReason::IncompleteFixed.into());
        }

        let count = if ty == "bool" {
            bool_count(bytes, array)?
        } else {
            length / width
        };
        within(count, max, "values")?;

        let values = match ty {
            "bool" => preview((0..count).map(|i| bytes[i / 8] & (1 << (i % 8)) != 0)),
            "i8" => preview(bytes.iter().map(|&byte| byte as i8)),
            "f32" => preview(bytes.as_chunks().0.iter().copied().map(f32::from_le_bytes)),
            "f64" => preview(bytes.as_chunks().0.iter().copied().map(f64::from_le_bytes)),
            _ => preview(bytes.iter()),
        };
        self.shortened |= count > PREVIEW;
        self.line(format_args!("[{ty}; {count}] = {values}"));
        Ok(count)
    }
}

const PREVIEW: usize = 10;

fn preview(values: impl ExactSizeIterator<Item = impl Debug>) -> String {
    let count = values.len();
    let mut text = String::from("[");
    for (index, value) in values.take(PREVIEW).enumerate() {
        if index != 0 {
            text.push_str(", ");
        }
        let _ = write!(text, "{value:?}");
    }

    if count > PREVIEW {
        text.push_str(", …");
    }
    text.push(']');
    text
}

fn bool_count(bytes: &[u8], array: Option<usize>) -> Result<usize, PakError> {
    let Some((&last, rest)) = bytes.split_last() else {
        return Ok(0);
    };

    if let Some(count) = array {
        if !count.is_multiple_of(8) && last >> (count % 8) != 0 {
            return Err(PakReason::NonzeroPadding.into());
        }
        return Ok(count);
    }

    if last == 0 {
        return Err(PakReason::MissingEndBit.into());
    }
    if rest.is_empty() && last == 1 {
        return Err(PakError::new("an empty bool list has no end bit"));
    }

    let tail = 7 - last.leading_zeros() as usize;
    Ok(rest.len().checked_mul(8).ok_or(PakReason::CountOverflow)? + tail)
}
