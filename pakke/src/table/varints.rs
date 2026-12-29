use super::{BLOCK, Lane, pack::load, plan::Blocks};
use crate::{Buffer, PakError, length_of, read_varint};
use core::array;

const MORE: u64 = 0x8080_8080_8080_8080;

fn zigzag<L: Lane>(value: L, signed: bool) -> u64 {
    if !signed {
        return value.wide();
    }

    let unused = 64 - L::BITS;
    let value = (value.wide() << unused) as i64 >> unused;
    (value << 1 ^ value >> 63) as u64
}

#[inline(never)]
pub fn size<L: Lane>(blocks: &Blocks<'_, L>, signed: bool, enough: usize) -> Option<usize> {
    let mut total = 0;
    for block in blocks.full() {
        total += match L::BITS {
            64 => lengths(block, signed),
            _ => {
                let block = unsigned(block, signed);
                (1..L::BITS.div_ceil(7)).fold(BLOCK, |sum, bytes| sum + longer(&block, bytes))
            }
        };
        if total >= enough {
            return None;
        }
    }
    total += lengths(blocks.last(), signed);
    (total < enough).then_some(total)
}

pub fn takes_enough<L: Lane>(blocks: &Blocks<'_, L>, signed: bool, enough: usize) -> bool {
    let average = enough.div_ceil(blocks.count.max(1));
    if average > L::BITS.div_ceil(7) as usize {
        return false;
    }

    let more = average.saturating_sub(1);
    let above = L::narrow(u64::MAX << (7 * more));
    let last = blocks.last();
    let long = last
        .iter()
        .filter(|&&value| L::narrow(zigzag(value, signed)).and(above) != L::ZERO);
    let mut total = last.len() + more * long.count();
    if total >= enough {
        return true;
    }
    for block in blocks.full() {
        let count = match signed {
            true => longer(&unsigned(block, true), more as u32),
            false => longer(block, more as u32),
        };
        total += BLOCK + more * count;
        if total >= enough {
            return true;
        }
    }
    false
}

#[cfg_attr(fast, inline(always))]
fn unsigned<L: Lane>(block: &[L; BLOCK], signed: bool) -> [L; BLOCK] {
    if !signed {
        return *block;
    }
    let top = L::narrow(1 << (L::BITS - 1));
    array::from_fn(|index| {
        let value = block[index];
        let sign = if value >= top { L::MAX } else { L::ZERO };
        value.plus(value).flip(sign)
    })
}

fn lengths<L: Lane>(values: &[L], signed: bool) -> usize {
    let values = values.iter();
    values
        .map(|&value| length_of(zigzag(value, signed)))
        .sum::<usize>()
}

#[cfg_attr(fast, inline(always))]
fn longer<L: Lane>(block: &[L; BLOCK], bytes: u32) -> usize {
    let above = L::narrow(u64::MAX << (7 * bytes));
    let count = block.iter().fold(L::ZERO, |count, &value| {
        count.plus(L::narrow((value.and(above) != L::ZERO).into()))
    });
    count.wide() as usize
}

#[inline(never)]
pub fn write<L: Lane>(
    blocks: &Blocks<'_, L>,
    signed: bool,
    enough: usize,
    bytes: &mut Buffer,
) -> Option<usize> {
    let start = bytes.len();
    let most = blocks.count * L::BITS.div_ceil(7) as usize;
    bytes.resize(start + enough.min(most) + SPARE, 0);

    let out = &mut bytes[start..];
    let mut at = 0;
    for block in blocks.all() {
        let Some(out) = out.get_mut(at..).filter(|_| at < enough) else {
            break;
        };
        at += write_block(block, signed, out);
    }

    let size = (at < enough || enough > most).then_some(at);
    bytes.truncate(start + size.unwrap_or(0));
    size
}

#[cfg_attr(fast, inline(always))]
fn write_block<L: Lane>(block: &[L], signed: bool, out: &mut [u8]) -> usize {
    let mut at = 0;
    for &value in block {
        let value = zigzag(value, signed);
        let length = usize::from(LENGTHS[value.leading_zeros() as usize]);

        let first = spread(value) | CONTINUES[length];
        if let Some(out) = out.get_mut(at..at + 8) {
            out.copy_from_slice(&first.to_le_bytes());
        }
        if L::BITS == 64
            && let Some(out) = out.get_mut(at + 8..at + 10)
        {
            let last = (value >> 56) as u8;
            let more = if length > 9 { 0x80 } else { 0 };
            out.copy_from_slice(&[last & 0x7f | more, last >> 7]);
        }
        at += length;
    }
    at
}

// We check the size between blocks. The last store can run past the last varint.
const SPARE: usize = BLOCK * 10 + 10;

const LENGTHS: [u8; 65] = {
    let mut lengths = [1; 65];
    let mut zeros = 0;
    while zeros < 64 {
        lengths[zeros] = length_of(u64::MAX >> zeros) as u8;
        zeros += 1;
    }
    lengths
};

const CONTINUES: [u64; 11] = {
    let mut masks = [MORE; 11];
    let mut length = 0;
    while length < 9 {
        masks[length] = match length {
            0 | 1 => 0,
            _ => MORE >> (8 * (9 - length)),
        };
        length += 1;
    }
    masks
};

#[cfg_attr(fast, inline(always))]
fn spread(value: u64) -> u64 {
    let value = value & 0x0fff_ffff | (value & 0x00ff_ffff_f000_0000) << 4;
    let value = value & 0x0000_3fff_0000_3fff | (value & 0x0fff_c000_0fff_c000) << 2;
    value & 0x007f_007f_007f_007f | (value & 0x3f80_3f80_3f80_3f80) << 1
}

#[cfg_attr(fast, inline(always))]
fn join(bytes: u64) -> u64 {
    let value = bytes & 0x007f_007f_007f_007f | (bytes & 0x7f00_7f00_7f00_7f00) >> 1;
    let value = value & 0x0000_3fff_0000_3fff | (value & 0x3fff_0000_3fff_0000) >> 2;
    value & 0x0fff_ffff | (value & 0x0fff_ffff_0000_0000) >> 4
}

#[inline(never)]
pub fn read<L: Lane>(bytes: &mut &[u8], signed: bool, values: &mut [L]) -> Result<(), PakError> {
    for into in values {
        let word = load(bytes, 0);
        let ends = !word & MORE;
        let length = ends.trailing_zeros() / 8 + 1;

        let last = word >> (8 * (length.min(8) - 1)) & 0xff;
        let value = if ends != 0 && (last != 0 || length == 1) && bytes.len() >= 8 {
            *bytes = bytes.get(length as usize..).unwrap_or_default();
            join(word & u64::MAX >> (64 - 8 * length))
        } else if let [_, _, _, _, _, _, _, _, ninth @ 0x80..=0xff, 1, rest @ ..] = *bytes
            && ends == 0
        {
            *bytes = rest;
            join(word & !MORE) | u64::from(ninth & 0x7f) << 56 | 1 << 63
        } else {
            read_varint(bytes)?
        };

        let number = match signed {
            true => value >> 1 ^ (value & 1).wrapping_neg(),
            false => value,
        };
        *into = L::narrow(number);
        if zigzag(*into, signed) != value {
            return Err(PakError::invalid("number out of range", Some(number)));
        }
    }
    Ok(())
}
