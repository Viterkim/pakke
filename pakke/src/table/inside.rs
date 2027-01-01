use super::{
    APART, BLOCK, Kind, Lane, Mode, What,
    plan::{Blocks, Plan, Planner, patches_length, write_patches, write_planned},
};
use crate::{Buffer, length_of, varint};
use alloc::vec::Vec;

/// A column made of other columns. We never put one of these inside another, `decode` would have to recurse.
pub enum Inside<L> {
    Scaled(Scaled<L>),
    Repeats(Repeats<L>),
}
impl<L: Lane> Inside<L> {
    /// Only worth calling when the plain plan needs `size` bytes for wide values.
    #[inline(never)]
    pub fn of(blocks: &Blocks<'_, L>, kind: Kind, size: usize) -> Option<(Self, Mode, usize)> {
        let mut best = None;
        let mut size = size;

        if kind.is_float
            && size > blocks.count
            && let Some(scaled) = Scaled::of(blocks, kind)
            && scaled.size < size
        {
            size = scaled.size;
            let mode = Mode::Scaled {
                divisor: scaled.divisor,
            };
            best = Some((Self::Scaled(scaled), mode, size));
        }

        if L::BITS >= 32
            && size > 2 * blocks.count
            && let Some(repeats) = Repeats::of(blocks, kind)
            && repeats.size < size
        {
            size = repeats.size;
            best = Some((Self::Repeats(repeats), Mode::Repeats, size));
        }
        best
    }

    pub fn write(&self, header: u8, bytes: &mut Buffer) {
        bytes.push(header);
        match self {
            Self::Scaled(scaled) => scaled.write(bytes),
            Self::Repeats(repeats) => repeats.write(bytes),
        }
    }
}

fn plain<L: Lane>(values: &[L], kind: Kind) -> Plan<L> {
    let blocks = &Blocks::list(values);
    let planner = Planner::new(blocks, kind);
    let raw = planner.raw();
    planner.packed(raw).smaller(raw)
}

/// Floats stored as `whole / divisor`, so 0.1, 0.2, 0.3 packs like 1, 2, 3.
/// The XOR patches fix every float where that isn't exact.
pub struct Scaled<L> {
    divisor: u64,
    whole: Vec<L>,
    plan: Plan<L>,
    patches: Vec<L>,
    size: usize,
}
impl<L: Lane> Scaled<L> {
    fn of(blocks: &Blocks<'_, L>, kind: Kind) -> Option<Self> {
        let divisor = divisor(blocks)?;
        let mut whole = Vec::with_capacity(blocks.count);
        let mut patches = Vec::new();
        let mut missed = 0;

        for block in blocks.all() {
            let start = whole.len();
            let mut numbers = [L::ZERO; BLOCK];
            let numbers = &mut numbers[..block.len()];
            multiply(block, divisor, numbers);

            // NaN arithmetic can keep the payload here and lose it on another CPU.
            if numbers.iter().copied().any(too_large) {
                let mut before = whole.last().copied().unwrap_or(L::ZERO);
                for number in &mut *numbers {
                    if too_large(*number) {
                        *number = before;
                    }
                    before = *number;
                }
            }

            let wrong = wrong_bits(numbers, block, divisor);
            if wrong.iter().any(|&bits| bits != L::ZERO) {
                missed += wrong.iter().filter(|&&bits| bits != L::ZERO).count();
                if missed > BLOCK / 4 + start / 4 {
                    return None;
                }
                patches.resize(start, L::ZERO);
                patches.extend_from_slice(&wrong[..block.len()]);
            }
            whole.extend_from_slice(numbers);
        }

        let plan = plain(&whole, Kind::signed(kind.bytes));
        let patches_size = patches_length(&Blocks::list(&patches), 0, L::ZERO, APART);
        let with_length = length_of(patches_size as u64) + patches_size;
        Some(Self {
            divisor,
            size: 1 + length_of(divisor) + plan.size + with_length,
            whole,
            plan,
            patches,
        })
    }

    fn write(&self, bytes: &mut Buffer) {
        varint(bytes, self.divisor);
        let kind = Kind::signed((L::BITS / 8) as u8);
        write_planned(&Blocks::list(&self.whole), kind, &self.plan, bytes);

        write_patches(&Blocks::list(&self.patches), 0, L::ZERO, APART, bytes);
    }
}

fn wrong_bits<L: Lane>(whole: &[L], floats: &[L], divisor: u64) -> [L; BLOCK] {
    let mut wrong = [L::ZERO; BLOCK];
    wrong[..whole.len()].copy_from_slice(whole);
    divide(&mut wrong[..whole.len()], divisor);

    for (wrong, &float) in wrong.iter_mut().zip(floats) {
        *wrong = wrong.flip(float);
    }
    wrong
}

const SAMPLE: usize = 32;

fn divisor<L: Lane>(blocks: &Blocks<'_, L>) -> Option<u64> {
    let mut sample = [L::ZERO; SAMPLE];
    let count = blocks.count.min(SAMPLE);
    let apart = blocks.count / count;
    for (index, value) in sample[..count].iter_mut().enumerate() {
        // Spread out because a lot of animations start at 0. With the same distance between them,
        // every sample from 0.0, 0.1, 0.2 can end up a whole number.
        let row = index * apart + index * 7 % apart;
        *value = blocks.values[row / BLOCK * blocks.stride + row % BLOCK];
    }
    let sample = &sample[..count];

    let max_misses = count / 8;
    let fits = |divisor: u64| {
        let mut misses = 0;
        for chunk in sample.chunks(8) {
            let mut whole = [L::ZERO; 8];
            multiply(chunk, divisor, &mut whole);
            let mut floats = whole;
            divide(&mut floats, divisor);

            for ((float, value), whole) in floats.iter().zip(chunk).zip(whole) {
                misses += usize::from(float != value || too_large(whole));
            }
            if misses > max_misses {
                return false;
            }
        }
        true
    };

    let (max_halvings, max_digits) = if L::BITS == 32 { (20, 6) } else { (40, 9) };
    let mut halvings = 0;
    for &value in sample {
        let needed = halvings_in(value);
        if needed <= max_halvings {
            halvings = needed.max(halvings);
        }
    }
    let halves = 1 << halvings;
    if halvings <= 6 && fits(halves) {
        return Some(halves);
    }

    let digits = (1..=max_digits).map(|digits| 10_u64.pow(digits));
    // Thirds are a 1.5x scale, 255 is a colour channel and 60 is a frame.
    let others = [halves, 3, 255, 60];
    digits.chain(others).find(|&divisor| fits(divisor))
}

/// With 6 decimals you can write any f32 around 1000, and save nothing.
fn too_large<L: Lane>(whole: L) -> bool {
    let limit = L::narrow(1 << if L::BITS == 32 { 22 } else { 50 });
    whole.plus(limit) > limit.plus(limit)
}

/// How many times you have to double the float to get a whole number.
fn halvings_in<L: Lane>(float: L) -> u32 {
    let (digits, bias) = if L::BITS == 32 {
        (23, 127)
    } else {
        (52_u32, 1023_u32)
    };
    let bits = float.wide() & (u64::MAX >> (65 - L::BITS));
    if bits == 0 {
        return 0;
    }

    let exponent = (bits >> digits) as u32;
    let zeros = (bits | 1 << digits).trailing_zeros();
    (bias + digits).saturating_sub(exponent + zeros)
}

// Adding this pushes the fraction out of the float, so the low bits are the rounded integer.
// `f64::round` needs std, and no SSE2 or AVX2 instruction converts an f64 to an i64.
pub const ROUND: f64 = 6_755_399_441_055_744.0;

fn multiply<L: Lane>(floats: &[L], divisor: u64, whole: &mut [L]) {
    let by = divisor as f64;
    if L::BITS == 32 {
        let floats = bytemuck::cast_slice::<L, u32>(floats);
        let whole = bytemuck::cast_slice_mut::<L, u32>(whole);
        for (whole, &float) in whole.iter_mut().zip(floats) {
            *whole = (f64::from(f32::from_bits(float)) * by + ROUND).to_bits() as u32;
        }
    } else if L::BITS == 64 {
        let floats = bytemuck::cast_slice::<L, u64>(floats);
        let whole = bytemuck::cast_slice_mut::<L, u64>(whole);
        for (whole, &float) in whole.iter_mut().zip(floats) {
            let rounded = (f64::from_bits(float) * by + ROUND).to_bits();
            *whole = rounded.wrapping_sub(ROUND.to_bits());
        }
    }
}

pub fn divide<L: Lane>(whole: &mut [L], divisor: u64) {
    if L::BITS == 32 {
        let by = divisor as f32;
        for value in bytemuck::cast_slice_mut::<L, u32>(whole) {
            *value = (value.cast_signed() as f32 / by).to_bits();
        }
    } else if L::BITS == 64 {
        let by = divisor as f64;
        for value in bytemuck::cast_slice_mut::<L, u64>(whole) {
            let whole = f64::from_bits(value.wrapping_add(ROUND.to_bits())) - ROUND;
            *value = (whole / by).to_bits();
        }
    }
}

/// Each different value once, then a small index per row.
pub struct Repeats<L> {
    different: Vec<L>,
    indexes: Vec<u8>,
    kind: Kind,
    different_plan: Plan<L>,
    indexes_plan: Plan<u8>,
    size: usize,
}
impl<L: Lane> Repeats<L> {
    fn of(blocks: &Blocks<'_, L>, kind: Kind) -> Option<Self> {
        let mut places = [0_u8; 1024];
        let mut different = Vec::with_capacity(BLOCK / 2);
        let mut indexes = Vec::with_capacity(BLOCK);

        for block in blocks.all() {
            for &value in block {
                let mut place = (value.wide().wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize;
                let index = loop {
                    let index = places[place];
                    // An empty place is 0, same as the first value.
                    match different.get(usize::from(index)) {
                        Some(&known) if known == value => break index,
                        Some(_) if index > 0 => place = (place + 1) % places.len(),
                        _ if different.len() == MAX_DIFFERENT => return None,
                        _ => {
                            let index = different.len() as u8;
                            different.push(value);
                            places[place] = index;
                            break index;
                        }
                    }
                };
                indexes.push(index);
            }

            if different.len() > indexes.len() / 2 {
                return None;
            }
        }

        let different_plan = plain(&different, kind);
        let indexes_plan = plain(&indexes, index_kind(different.len()));
        let with_count = 1 + length_of(different.len() as u64);
        Some(Self {
            size: with_count + different_plan.size + indexes_plan.size,
            different,
            indexes,
            kind,
            different_plan,
            indexes_plan,
        })
    }

    fn write(&self, bytes: &mut Buffer) {
        varint(bytes, self.different.len() as u64);
        let different = &Blocks::list(&self.different);
        write_planned(different, self.kind, &self.different_plan, bytes);

        let kind = index_kind(self.different.len());
        write_planned(
            &Blocks::list(&self.indexes),
            kind,
            &self.indexes_plan,
            bytes,
        );
    }
}

pub const MAX_DIFFERENT: usize = 256;

pub fn index_kind(different: usize) -> Kind {
    Kind {
        what: What::Number,
        ..Kind::tag(different)
    }
}
