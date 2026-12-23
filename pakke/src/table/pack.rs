use core::array;

/// The unsigned number a column holds, a signed one goes in as its bits.
pub trait Lane: bytemuck::Pod + Ord {
    const BITS: u32 = size_of::<Self>() as u32 * 8;
    const ZERO: Self;
    const MAX: Self;

    fn wide(self) -> u64;
    fn narrow(value: u64) -> Self;
    fn plus(self, other: Self) -> Self;
    fn minus(self, other: Self) -> Self;
    fn flip(self, sign: Self) -> Self;
    fn or(self, other: Self) -> Self;
    fn and(self, other: Self) -> Self;
    fn from_bytes(bytes: [u8; 8]) -> [Self; 8];

    /// Reads `width` bits each and adds `base`, for the widths no smaller lane can hold.
    fn unpack(bytes: &[u8], width: u32, base: Self, values: &mut [[Self; 8]]);

    /// Writes `width` bits each, up to 8 zero bytes can end up after the last group.
    fn pack(values: &[[Self; 8]], width: u32, bytes: &mut [u8]);
}

macro_rules! lane {
    ($($lane:ty: $($width:literal)*),* $(,)?) => { $(
        impl Lane for $lane {
            const ZERO: Self = 0;
            const MAX: Self = Self::MAX;

            #[cfg_attr(fast, inline(always))]
            fn wide(self) -> u64 {
                self as u64
            }

            #[cfg_attr(fast, inline(always))]
            fn narrow(value: u64) -> Self {
                value as Self
            }

            #[cfg_attr(fast, inline(always))]
            fn plus(self, other: Self) -> Self {
                self.wrapping_add(other)
            }

            #[cfg_attr(fast, inline(always))]
            fn minus(self, other: Self) -> Self {
                self.wrapping_sub(other)
            }

            #[cfg_attr(fast, inline(always))]
            fn flip(self, sign: Self) -> Self {
                self ^ sign
            }

            #[cfg_attr(fast, inline(always))]
            fn or(self, other: Self) -> Self {
                self | other
            }

            #[cfg_attr(fast, inline(always))]
            fn and(self, other: Self) -> Self {
                self & other
            }

            #[cfg_attr(fast, inline(always))]
            fn from_bytes(bytes: [u8; 8]) -> [Self; 8] {
                bytes.map(|byte| byte as Self)
            }

            #[inline(never)]
            fn unpack(bytes: &[u8], width: u32, base: Self, values: &mut [[Self; 8]]) {
                match width {
                    $($width => unpack::<$width, Self>(bytes, base, values),)*
                    _ => read_raw(bytes, values.as_flattened_mut()),
                }
            }

            #[inline(never)]
            fn pack(values: &[[Self; 8]], width: u32, bytes: &mut [u8]) {
                match width {
                    $($width => pack::<$width, Self>(values, bytes),)*
                    _ => write_raw(values.as_flattened(), bytes),
                }
            }
        }
    )* };
}
lane!(
    u8: 1 2 3 4 5 6 7,
    u16: 9 10 11 12 13 14,
    u32: 17 18 19 20 21 22 23 24 25 26 27 28,
    u64: 36 40 44 48 52 56,
);

/// The widths there's a loop for, anything in between goes up to the next one.
pub fn round(width: u32) -> u32 {
    match width {
        0..15 | 17..29 => width,
        15..17 => 16,
        29..33 => 32,
        33..57 => width.next_multiple_of(4),
        _ => 64,
    }
}

pub fn is_width(width: u32) -> bool {
    width <= 64 && round(width) == width
}

#[cfg_attr(fast, inline(always))]
pub fn load(bytes: &[u8], at: usize) -> u64 {
    match bytes.get(at..at + 8) {
        Some(word) => u64::from_le_bytes(array::from_fn(|index| word[index])),
        None => 0,
    }
}

#[cfg_attr(fast, inline(always))]
fn store(bytes: &mut [u8], at: usize, word: u64) {
    if let Some(slot) = bytes.get_mut(at..at + 8) {
        slot.copy_from_slice(&word.to_le_bytes());
    }
}

// Eight values always end on a whole byte. Reading them takes 8 bytes more than they have,
// which the last ones in a message get from a copy.
#[cfg_attr(fast, inline(always))]
fn unpack<const W: usize, L: Lane>(bytes: &[u8], base: L, values: &mut [[L; 8]]) {
    let mut bytes = bytes;
    let mut values = values;

    if W == 1 {
        let (blocks, rest) = values.as_chunks_mut::<8>();
        for (block, word) in blocks.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *block = word.map(|byte| {
                let bits = u64::from_le_bytes(BITS[usize::from(byte)]);
                L::from_bytes(plus(bits, base))
            });
        }
        bytes = bytes.get(blocks.len() * 8..).unwrap_or_default();
        values = rest;
    }

    let ready = bytes.len().saturating_sub(8) / W;
    let (now, last) = values.split_at_mut(ready.min(values.len()));
    groups::<W, L>(bytes, base, now);
    if last.is_empty() {
        return;
    }

    let bytes = bytes.get(now.len() * W..).unwrap_or_default();
    let mut end = [0; 80];
    if let Some(end) = end.get_mut(..bytes.len()) {
        end.copy_from_slice(bytes);
    }
    groups::<W, L>(&end, base, last);
}

#[cfg_attr(fast, inline(always))]
fn groups<const W: usize, L: Lane>(bytes: &[u8], base: L, values: &mut [[L; 8]]) {
    let mut at = 0;

    for group in values {
        let Some(window) = bytes.get(at..at + W + 8) else {
            return;
        };
        at += W;

        *group = if W == 1 {
            L::from_bytes(plus(u64::from_le_bytes(BITS[usize::from(window[0])]), base))
        } else if W < 8 {
            L::from_bytes(plus(spread::<W>(window), base))
        } else {
            array::from_fn(|index| {
                let bit = index * W;
                let value = load(window, bit / 8) >> (bit % 8) & (u64::MAX >> (64 - W));
                L::narrow(value).plus(base)
            })
        };
    }
}

// Pulls the top half of the bits up to the top half of the word, then the same in each half.
#[cfg_attr(fast, inline(always))]
fn spread<const W: usize>(window: &[u8]) -> u64 {
    let word = load(window, 0);
    let ones = |count: usize| u64::MAX >> (64 - count);

    let mask = ones(4 * W);
    let word = word & mask | (word >> (4 * W) & mask) << 32;
    let mask = ones(2 * W) * 0x0000_0001_0000_0001;
    let word = word & mask | (word >> (2 * W) & mask) << 16;
    let mask = ones(W) * 0x0001_0001_0001_0001;
    word & mask | (word >> W & mask) << 8
}

/// Adds the base to eight bytes at once, without one spilling into the next.
#[cfg_attr(fast, inline(always))]
fn plus<L: Lane>(word: u64, base: L) -> [u8; 8] {
    let base = base.wide().wrapping_mul(0x0101_0101_0101_0101);
    let top = 0x8080_8080_8080_8080;

    let sum = (word & !top).wrapping_add(base & !top) ^ (word ^ base) & top;
    sum.to_le_bytes()
}

#[cfg_attr(fast, inline(always))]
fn pack<const W: usize, L: Lane>(values: &[[L; 8]], bytes: &mut [u8]) {
    let mut values = values;
    let mut at = 0;

    if W == 1 {
        let (blocks, rest) = values.as_chunks::<8>();
        for (block, bytes) in blocks.iter().zip(bytes.as_chunks_mut::<8>().0) {
            *bytes = array::from_fn(|index| squeeze::<W, L>(&block[index]) as u8);
        }
        values = rest;
        at = blocks.len() * 8;
    }

    for group in values {
        let Some(window) = bytes.get_mut(at..at + W + 8) else {
            return;
        };
        at += W;

        if W < 8 {
            store(window, 0, squeeze::<W, L>(group));
            continue;
        }

        let mut word = 0;
        for (index, value) in group.iter().enumerate() {
            let value = value.wide();
            let bit = index * W;
            let used = bit % 64;

            word |= value << used;
            if used + W >= 64 {
                store(window, bit / 64 * 8, word);
                word = if used == 0 { 0 } else { value >> (64 - used) };
            }
        }
        if !W.is_multiple_of(8) {
            store(window, W / 8 * 8, word);
        }
    }
}

#[cfg_attr(fast, inline(always))]
fn squeeze<const W: usize, L: Lane>(group: &[L; 8]) -> u64 {
    let bytes = group.map(|value| value.wide() as u8);
    let word = u64::from_le_bytes(bytes);

    // Same as above, the copies line up so the top byte gets one bit from each.
    if W == 1 {
        return word.wrapping_mul(0x0102_0408_1020_4080) >> 56;
    }

    let mask = 0x00ff_00ff_00ff_00ff;
    let word = word & mask | (word >> 8 & mask) << W;
    let mask = 0x0000_ffff_0000_ffff;
    let word = word & mask | (word >> 16 & mask) << (2 * W);
    word & 0xffff_ffff | (word >> 32) << (4 * W)
}

pub fn read_raw<L: Lane>(bytes: &[u8], values: &mut [L]) {
    if cfg!(target_endian = "little") {
        let slots = bytemuck::cast_slice_mut::<L, u8>(values);
        let count = slots.len().min(bytes.len());
        slots[..count].copy_from_slice(&bytes[..count]);
        return;
    }

    for (value, bytes) in values.iter_mut().zip(bytes.chunks_exact(size_of::<L>())) {
        let word = bytes
            .iter()
            .rev()
            .fold(0, |word, &byte| word << 8 | u64::from(byte));
        *value = L::narrow(word);
    }
}

pub fn write_raw<L: Lane>(values: &[L], bytes: &mut [u8]) {
    if cfg!(target_endian = "little") {
        let values = bytemuck::cast_slice::<L, u8>(values);
        let count = values.len().min(bytes.len());
        bytes[..count].copy_from_slice(&values[..count]);
        return;
    }

    for (value, slot) in values.iter().zip(bytes.chunks_exact_mut(size_of::<L>())) {
        slot.copy_from_slice(&value.wide().to_le_bytes()[..size_of::<L>()]);
    }
}

static BITS: [[u8; 8]; 256] = digits(2);
pub static FIVES: [[u8; 5]; 243] = digits(3);
pub static THREES: [[u8; 3]; 216] = digits(6);

const fn digits<const EACH: usize, const BYTES: usize>(radix: usize) -> [[u8; EACH]; BYTES] {
    let mut table = [[0; EACH]; BYTES];
    let mut byte = 0;
    while byte < BYTES {
        let mut left = byte;
        let mut digit = 0;
        while digit < EACH {
            table[byte][digit] = (left % radix) as u8;
            left /= radix;
            digit += 1;
        }
        byte += 1;
    }
    table
}
