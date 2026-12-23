use super::{
    BASE, BLOCK, FIVE, Kind, Lane, Mode, PATCH, STEP, THREE,
    pack::{round, write_raw},
};
use crate::{Buffer, length_of, varint};
use core::array;

/// Under this many it's quicker to do them one by one.
pub const FEW: usize = 32;

/// The numbers of one column, 64 of them every `stride`.
pub struct Blocks<'a, L> {
    pub values: &'a [L],
    pub stride: usize,
    pub count: usize,
}
impl<'a, L: Lane> Blocks<'a, L> {
    pub fn list(values: &'a [L]) -> Self {
        Self {
            values,
            stride: BLOCK,
            count: values.len(),
        }
    }

    /// The ones that are full. A loop over an array is a lot tighter than one over a slice.
    #[cfg_attr(fast, inline(always))]
    fn full(&self) -> impl Iterator<Item = &'a [L; BLOCK]> + use<'a, L> {
        self.values
            .chunks(self.stride)
            .take(self.count / BLOCK)
            .filter_map(|chunk| chunk.first_chunk())
    }

    fn last(&self) -> &'a [L] {
        let start = self.count / BLOCK * self.stride;
        let last = self.values.get(start..).unwrap_or_default();
        last.get(..self.count % BLOCK).unwrap_or_default()
    }

    fn all(&self) -> impl Iterator<Item = &'a [L]> + use<'a, L> {
        self.full().map(|block| &block[..]).chain([self.last()])
    }
}

/// What the header of a column says.
#[derive(Clone, Copy)]
struct Plan<L> {
    mode: Mode,
    width: u32,
    base: L,
    step: L,
    size: usize,
}
impl<L: Lane> Plan<L> {
    #[cfg_attr(fast, inline(always))]
    fn new(mode: Mode, width: u32, base: L, step: L, kind: Kind, count: usize) -> Self {
        let based = 1 + length_of(signless(base, kind.signed));
        let header = match mode {
            Mode::Bits | Mode::Digits { .. } if base == L::ZERO => 1,
            Mode::Bits | Mode::Digits { .. } => based,
            Mode::Steps => based + length_of(signless(step, true)),
            Mode::Patched { extra: _ } => based + 3,
        };

        Self {
            mode,
            width,
            base,
            step,
            size: mode.bytes(width, count).unwrap_or(usize::MAX - header) + header,
        }
    }

    fn header(&self) -> u8 {
        let width = self.width as u8;
        match self.mode {
            Mode::Bits if self.base == L::ZERO => width,
            Mode::Bits => BASE + width,
            Mode::Steps => STEP + width,
            Mode::Digits { radix: _, each } => {
                let digits = if each == 5 { FIVE } else { THREE };
                digits + u8::from(self.base != L::ZERO)
            }
            Mode::Patched { extra: _ } => PATCH + width,
        }
    }
}

/// A signed number goes out as zigzag, so small ones stay small.
fn signless<L: Lane>(value: L, signed: bool) -> u64 {
    if !signed {
        return value.wide();
    }

    let unused = 64 - L::BITS;
    let value = (value.wide() << unused) as i64 >> unused;
    (value << 1 ^ value >> 63) as u64
}

fn bits<L: Lane>(value: L) -> u32 {
    64 - value.wide().leading_zeros()
}

fn ones<L: Lane>(width: u32) -> L {
    L::narrow(u64::MAX.checked_shr(64 - width).unwrap_or(0))
}

/// The bit that makes a number negative.
fn top<L: Lane>() -> L {
    L::narrow(1 << (L::BITS - 1))
}

/// The lowest and the highest one. They're counted from the lowest the type has, so they compare
/// like the numbers do when there's negative ones.
#[derive(Clone, Copy)]
struct Range<L> {
    low: L,
    high: L,
}
impl<L: Lane> Range<L> {
    // Knowing there's 64 of them only gets every loop unrolled into a few KB.
    #[inline(never)]
    fn of(values: &[L], sign: L) -> Self {
        let mut low = L::MAX;
        let mut high = L::ZERO;
        for value in values {
            let value = value.flip(sign);
            low = low.min(value);
            high = high.max(value);
        }
        Self { low, high }
    }

    fn width(self) -> u32 {
        round(bits(self.high.minus(self.low)))
    }

    /// The first ones tell how many bits it takes. Checking that the rest fit is a lot less work
    /// than finding their range, so that comes first, with the bits they had left over used as
    /// room on both sides.
    #[inline(never)]
    fn extend<I: Iterator<Item = [L; BLOCK]>>(
        self,
        sign: L,
        last: &[L],
        blocks: impl Fn() -> I,
    ) -> Self {
        let width = self.width();
        if L::BITS >= 32 && width < L::BITS {
            let mask = ones::<L>(width);
            let room = mask.minus(self.high.minus(self.low));
            let floor = if self.low >= sign { sign } else { L::ZERO };
            let low = if self.low.minus(floor) <= room {
                floor
            } else {
                let low = self.low.minus(L::narrow(room.wide() / 2));
                low.min(L::MAX.minus(mask))
            };

            let mut any = L::ZERO;
            for block in blocks() {
                for value in block {
                    any = any.or(value.flip(sign).minus(low));
                }
                if any > mask {
                    break;
                }
            }
            for value in last {
                any = any.or(value.flip(sign).minus(low));
            }

            if any <= mask {
                return Self {
                    low,
                    high: low.plus(mask),
                };
            }
        }

        let Self { mut low, mut high } = self;
        for block in blocks() {
            for value in block {
                let value = value.flip(sign);
                low = low.min(value);
                high = high.max(value);
            }
        }
        for value in last {
            let value = value.flip(sign);
            low = low.min(value);
            high = high.max(value);
        }
        Self { low, high }
    }
}

/// The step up to each number from the one before it.
#[inline(never)]
fn steps<L: Lane>(block: &[L; BLOCK], before: L) -> [L; BLOCK] {
    let mut steps = *block;
    steps[0] = steps[0].minus(before);
    for index in 1..BLOCK {
        steps[index] = block[index].minus(block[index - 1]);
    }
    steps
}

struct Planner<'b, 'a, L> {
    blocks: &'b Blocks<'a, L>,
    kind: Kind,
    /// The bit that's flipped to make negative numbers the low ones.
    sign: L,
}
impl<L: Lane> Planner<'_, '_, L> {
    #[cfg_attr(fast, inline(always))]
    fn plan(&self, mode: Mode, width: u32, base: L, step: L) -> Plan<L> {
        Plan::new(mode, width, base, step, self.kind, self.blocks.count)
    }

    fn best(&self) -> Plan<L> {
        // The last bytes of an array don't fill the word they're in.
        let whole = 64 - self.kind.span.leading_zeros();
        let raw = self.plan(Mode::Bits, round(whole), L::ZERO, L::ZERO);
        let count = self.blocks.count;
        let mut best = raw;

        let Some(first) = self.blocks.full().next() else {
            return self.few(raw);
        };

        if let Some(same) = self.mostly_one(first) {
            // Less than a bit each, nothing else gets there.
            if same.size <= count / 8 {
                return same;
            }
            best = same;
        }

        let range = Range::of(first, self.sign);
        let step = if L::BITS > 8 {
            let steps = steps(first, first[0].plus(first[0]).minus(first[1]));
            Some(Range::of(&steps, top()))
        } else {
            None
        };

        // Two bits less each is what makes adding them up worth it.
        let step = step.filter(|step| step.width() <= self.kind.worth.into());
        if let Some(step) = step
            && step.width() + 2 <= range.width()
            && let Some(steps) = self.steps(step, first[0], range.width() - 2)
        {
            return self.smallest(best, steps);
        }

        // Looking at the rest only makes it wider, so some of them are settled by now.
        let widest = range.low == L::ZERO && range.high.wide() == self.kind.span;
        let range = if widest || range.width() > self.kind.worth.into() {
            range
        } else {
            range.extend(self.sign, self.blocks.last(), || {
                self.blocks.full().copied()
            })
        };
        let bits = if range.width() > self.kind.worth.into() {
            raw
        } else {
            self.bits(range)
        };

        if let Some(step) = step
            && step.width() + 2 <= bits.width
            && let Some(steps) = self.steps(step, first[0], bits.width - 2)
        {
            return self.smallest(best, steps);
        }

        best = self.smallest(best, bits);
        if let Some(patched) = self.mostly_small(first, range, bits.width) {
            best = self.smallest(best, patched);
        }

        if best.width > self.kind.worth.into() || best.size >= raw.size {
            return raw;
        }
        best
    }

    fn smallest(&self, best: Plan<L>, other: Plan<L>) -> Plan<L> {
        if other.size < best.size { other } else { best }
    }

    /// Under 64 of them, where a pass over them costs less than a clever guess.
    fn few(&self, raw: Plan<L>) -> Plan<L> {
        let values = self.blocks.last();
        let mut best = self.bits(Range::of(values, self.sign));
        if best.width == 0 && best.mode == Mode::Bits {
            return best;
        }

        if L::BITS > 8 && values.len() > 2 && best.width > 2 {
            let mut range = Range {
                low: L::MAX,
                high: L::ZERO,
            };
            for (value, before) in values[1..].iter().zip(values) {
                let step = value.minus(*before).flip(top());
                range.low = range.low.min(step);
                range.high = range.high.max(step);
            }

            if range.width() + 2 <= best.width {
                let step = range.low.flip(top());
                let steps = self.plan(Mode::Steps, range.width(), values[0], step);
                best = self.smallest(best, steps);
            }
        }

        if best.width > self.kind.worth.into() || best.size >= raw.size {
            return raw;
        }
        best
    }

    fn bits(&self, range: Range<L>) -> Plan<L> {
        let Range { low, high } = range;
        let base = low.flip(self.sign);
        let mut best = self.plan(Mode::Bits, range.width(), base, L::ZERO);

        // Counting from 0 saves the base, and the reader adding it.
        let zero = low >= self.sign;
        let above = high.minus(self.sign);
        if zero && base != L::ZERO {
            let zero = self.plan(Mode::Bits, round(bits(above)), L::ZERO, L::ZERO);
            if zero.size <= best.size {
                best = zero;
            }
        }

        if L::BITS == 8 {
            let digits = match high.minus(low).wide() {
                2 => Some((Mode::FIVE, 2)),
                4 | 5 => Some((Mode::THREE, 5)),
                _ => None,
            };
            if let Some((mode, most)) = digits {
                let base = if zero && above.wide() <= most {
                    L::ZERO
                } else {
                    base
                };
                best = self.smallest(best, self.plan(mode, 0, base, L::ZERO));
            }
        }
        best
    }

    #[inline(never)]
    fn steps(&self, first: Range<L>, start: L, most: u32) -> Option<Plan<L>> {
        let before = start.minus(first.low.flip(top()));

        // The first number has no step, so it gets one that fits.
        let blocks = || {
            self.blocks.full().scan(before, |before, block| {
                let steps = steps(block, *before);
                *before = block[BLOCK - 1];
                Some(steps)
            })
        };

        let mut last = [L::ZERO; BLOCK];
        let values = self.blocks.last();
        let mut before = self
            .blocks
            .full()
            .last()
            .map_or(before, |block| block[BLOCK - 1]);
        for (step, &value) in last.iter_mut().zip(values) {
            *step = value.minus(before);
            before = value;
        }

        let range = first.extend(top(), &last[..values.len()], blocks);
        let width = range.width();
        (width <= most).then(|| self.plan(Mode::Steps, width, start, range.low.flip(top())))
    }

    /// When nearly all of them are the same number, only the others get written.
    #[inline(never)]
    fn mostly_one(&self, first: &[L; BLOCK]) -> Option<Plan<L>> {
        let [a, b, c] = [first[0], first[BLOCK / 3], first[BLOCK * 2 / 3]];
        let most = if a == b || a == c {
            a
        } else if b == c {
            b
        } else {
            return None;
        };
        self.patched(0, most)
    }

    /// When most of them are small, the few big ones don't get to decide how wide all of them are.
    #[inline(never)]
    fn mostly_small(&self, first: &[L; BLOCK], range: Range<L>, width: u32) -> Option<Plan<L>> {
        if width < 4 {
            return None;
        }

        // Counting how many have either of the top two bits is quick, and most columns stop here.
        let base = if range.low >= self.sign && bits(range.high.minus(self.sign)) <= width {
            L::ZERO
        } else {
            range.low.flip(self.sign)
        };
        let quarter = ones::<L>(width - 2);
        let mut big = L::ZERO;
        for value in first {
            big = big.plus(L::narrow((value.minus(base) > quarter).into()));
        }
        if big.wide() > BLOCK as u64 / 8 {
            return None;
        }

        let mut widths = [0_u32; 65];
        for value in first {
            widths[bits(value.minus(base)) as usize] += 1;
        }

        let mut best = (u32::MAX, 0);
        let mut above = 0;
        for low in (1..width).rev() {
            above += widths[low as usize + 1];
            let extra = 8 + 7 * (width - low).div_ceil(7);
            let cost = BLOCK as u32 * low + above * extra;
            if round(low) == low && cost < best.0 {
                best = (cost, low);
            }
        }

        self.patched(best.1, base)
    }

    #[inline(never)]
    fn patched(&self, width: u32, base: L) -> Option<Plan<L>> {
        let count = self.blocks.count;
        let mut patches = 0;
        let mut any = L::ZERO;
        let mut seen = 0;

        for block in self.blocks.full() {
            let mut here = L::ZERO;
            for &value in block {
                let above = above(value, base, width);
                any = any.or(above);
                here = here.plus(L::narrow((above != L::ZERO).into()));
            }

            patches += here.wide() as usize;
            seen += BLOCK;
            if patches > 4 + seen / 8 {
                return None;
            }
        }
        for &value in self.blocks.last() {
            let above = above(value, base, width);
            any = any.or(above);
            patches += usize::from(above != L::ZERO);
        }

        if patches == 0 {
            return Some(self.plan(Mode::Bits, width, base, L::ZERO));
        }

        let extra = 64 - ((any.wide() >> width) - 1).leading_zeros();
        let gap = usize::BITS - (count / patches).leading_zeros();
        if extra + usize::BITS - count.leading_zeros() > 64 {
            return None;
        }
        let mut plan = self.plan(Mode::Patched { extra: extra as u8 }, width, base, L::ZERO);
        plan.size += patches * (extra + gap).div_ceil(7) as usize;
        Some(plan)
    }
}

/// What `width` bits have no room for. With none at all it's what makes it different from the base.
#[cfg_attr(fast, inline(always))]
fn above<L: Lane>(value: L, base: L, width: u32) -> L {
    if width == 0 {
        value.flip(base)
    } else {
        value.minus(base).and(L::MAX.minus(ones(width)))
    }
}

/// Writes one column. The reader knows how many there are, so that's not in it.
pub fn write_numbers<L: Lane>(blocks: &Blocks<'_, L>, kind: Kind, bytes: &mut Buffer) {
    if blocks.count == 0 {
        return;
    }

    let sign = if kind.signed { top() } else { L::ZERO };
    let plan = Planner { blocks, kind, sign }.best();

    // The last eight get packed whole, and that writes 8 bytes past them.
    let room = plan.width as usize + 8;
    let size = plan.mode.bytes(plan.width, blocks.count).unwrap_or(0);

    // What the patches take is a guess and can be thousands too many, so a buffer only grows for that when it has to grow anyway.
    if bytes.capacity() - bytes.len() < size.saturating_add(room) {
        bytes.reserve(plan.size.saturating_add(room));
    }
    bytes.push(plan.header());

    let base = signless(plan.base, kind.signed);
    match plan.mode {
        Mode::Bits | Mode::Digits { .. } => {
            if base != 0 {
                varint(bytes, base);
            }
        }
        Mode::Steps => {
            varint(bytes, base);
            varint(bytes, signless(plan.step, true));
        }
        Mode::Patched { extra } => {
            varint(bytes, base);
            return write_patched(blocks, &plan, extra, bytes);
        }
    }

    let raw = plan.mode == Mode::Bits && plan.width == L::BITS;
    if raw && blocks.stride == BLOCK && cfg!(target_endian = "little") {
        let values = &blocks.values[..blocks.count];
        bytes.extend_from_slice(bytemuck::cast_slice(values));
        return;
    }

    let bits = match plan.mode {
        Mode::Bits | Mode::Steps => true,
        Mode::Digits { .. } | Mode::Patched { .. } => false,
    };
    if bits && plan.width == 0 {
        return;
    }
    if bits && blocks.count < FEW && !raw {
        return write_few(blocks.last(), &plan, bytes);
    }

    let start = bytes.len();
    bytes.resize(start + size + room, 0);
    let out = &mut bytes[start..];

    match plan.mode {
        Mode::Bits if raw => {
            for (block, out) in blocks.all().zip(out.chunks_mut(size_of::<[L; BLOCK]>())) {
                write_raw(block, out);
            }
        }
        Mode::Bits | Mode::Patched { .. } => write_bits(blocks, plan.base, plan.width, out),
        Mode::Steps => write_steps(blocks, &plan, out),
        Mode::Digits { .. } if L::BITS > 8 => {}
        Mode::Digits { radix: 3, each: _ } => write_digits::<L, 5>(blocks, plan.base, 3, out),
        Mode::Digits { radix, each: _ } => write_digits::<L, 3>(blocks, plan.base, radix, out),
    }
    bytes.truncate(start + size);
}

#[inline(never)]
fn write_bits<L: Lane>(blocks: &Blocks<'_, L>, base: L, width: u32, out: &mut [u8]) {
    #[inline(never)]
    fn through<L: Lane, S: Lane>(blocks: &Blocks<'_, L>, base: L, width: u32, out: &mut [u8]) {
        let mut out = out;
        if S::BITS == L::BITS && base == L::ZERO && blocks.stride == BLOCK {
            let full = blocks.count / BLOCK * BLOCK;
            let values = bytemuck::cast_slice::<L, S>(&blocks.values[..full]);
            S::pack(values.as_chunks().0, width, out);
            out = &mut out[full / 8 * width as usize..];
        } else {
            for block in blocks.full() {
                let small: [S; BLOCK] =
                    array::from_fn(|index| S::narrow(block[index].minus(base).wide()));
                S::pack(small.as_chunks().0, width, out);
                out = &mut out[BLOCK / 8 * width as usize..];
            }
        }

        let last = blocks.last();
        if last.is_empty() {
            return;
        }
        let mut small = [S::ZERO; BLOCK];
        for (small, value) in small.iter_mut().zip(last) {
            *small = S::narrow(value.minus(base).wide());
        }
        S::pack(&small.as_chunks().0[..last.len().div_ceil(8)], width, out);
    }

    match width {
        0 => {}
        1..=8 => through::<L, u8>(blocks, base, width, out),
        9..=16 if L::BITS > 8 => through::<L, u16>(blocks, base, width, out),
        17..=32 if L::BITS > 16 => through::<L, u32>(blocks, base, width, out),
        _ if L::BITS > 32 => through::<L, u64>(blocks, base, width, out),
        _ => {}
    }
}

/// One at a time, the loops that do eight have a lot to get ready before they start.
fn write_few<L: Lane>(values: &[L], plan: &Plan<L>, bytes: &mut Buffer) {
    let steps = plan.mode == Mode::Steps;
    let mut below = if steps {
        plan.base.minus(plan.step)
    } else {
        plan.base
    };

    let mut word = 0;
    let mut used = 0;
    for &value in values {
        let off = value.minus(below).minus(plan.step).wide();
        if steps {
            below = value;
        }

        word |= off << used;
        used += plan.width;
        if used >= 64 {
            bytes.extend_from_slice(&u64::to_le_bytes(word));
            used -= 64;
            word = off.checked_shr(plan.width - used).unwrap_or(0);
        }
    }
    bytes.extend_from_slice(&word.to_le_bytes()[..used.div_ceil(8) as usize]);
}

fn write_steps<L: Lane>(blocks: &Blocks<'_, L>, plan: &Plan<L>, out: &mut [u8]) {
    let mut before = plan.base.minus(plan.step);
    let mut out = out;

    for block in blocks.full() {
        let off = steps(block, before);
        before = block[BLOCK - 1];

        write_bits(&Blocks::list(&off), plan.step, plan.width, out);
        out = &mut out[BLOCK / 8 * plan.width as usize..];
    }

    let last = blocks.last();
    let mut off = [L::ZERO; BLOCK];
    for (off, &value) in off.iter_mut().zip(last) {
        *off = value.minus(before);
        before = value;
    }
    write_bits(
        &Blocks::list(&off[..last.len()]),
        plan.step,
        plan.width,
        out,
    );
}

/// Each block starts on a byte, so nobody has to remember half of one.
fn write_digits<L: Lane, const EACH: usize>(
    blocks: &Blocks<'_, L>,
    base: L,
    radix: u8,
    out: &mut [u8],
) {
    let size = BLOCK.div_ceil(EACH);
    // One multiplication does all of them, the last byte that has every digit in it is the sum.
    let powers = (0..EACH as u32).fold(0, |powers, index| {
        powers | u64::from(radix).pow(index) << (8 * (EACH as u32 - 1 - index))
    });

    for (block, out) in blocks.all().zip(out.chunks_mut(size)) {
        let mut digits = [0; BLOCK + 8];
        for (digit, value) in digits.iter_mut().zip(block) {
            *digit = value.minus(base).wide() as u8;
        }

        for (index, out) in out.iter_mut().take(block.len().div_ceil(EACH)).enumerate() {
            let digits: [u8; 8] = array::from_fn(|digit| digits[index * EACH + digit]);
            let sum = u64::from_le_bytes(digits).wrapping_mul(powers);
            *out = (sum >> (8 * (EACH - 1))) as u8;
        }
    }
}

/// The bits of all of them, then how many bytes the patches take and those. Each one has how many
/// rows it skips and the bits its row is missing.
fn write_patched<L: Lane>(blocks: &Blocks<'_, L>, plan: &Plan<L>, extra: u8, bytes: &mut Buffer) {
    let Plan { width, base, .. } = *plan;
    bytes.push(extra);

    let size = plan.mode.bytes(width, blocks.count).unwrap_or(0);
    let start = bytes.len();
    bytes.resize(start + size + width as usize + 8, 0);
    write_low_bits(blocks, base, width, &mut bytes[start..]);
    bytes.truncate(start + size);

    let length = bytes.len();
    bytes.push(0);

    let mut row = 0;
    let mut next = 0;
    for block in blocks.all() {
        let mut missing = [L::ZERO; BLOCK];
        for (missing, &value) in missing.iter_mut().zip(block) {
            *missing = above(value, base, width);
        }

        // Nearly all of them fit, so it's quicker to find that out for a few at once.
        for few in missing.as_chunks::<8>().0 {
            if few.iter().fold(L::ZERO, |any, &missing| any.or(missing)) != L::ZERO {
                for (index, &missing) in few.iter().enumerate() {
                    if missing != L::ZERO {
                        let skipped = (row + index - next) as u64;
                        varint(bytes, skipped << extra | ((missing.wide() >> width) - 1));
                        next = row + index + 1;
                    }
                }
            }
            row += few.len();
        }
    }

    // Most of the time there's less than 128 bytes of them and the length fits where it is.
    let patches = length + 1..bytes.len();
    let size = patches.len() as u64;
    let more = length_of(size) - 1;
    bytes.resize(patches.end + more, 0);
    bytes.copy_within(patches, length + 1 + more);
    for index in 0..=more {
        let next = if index < more { 0x80 } else { 0 };
        bytes[length + index] = (size >> (7 * index)) as u8 & 0x7f | next;
    }
}

fn write_low_bits<L: Lane>(blocks: &Blocks<'_, L>, base: L, width: u32, out: &mut [u8]) {
    if width == 0 {
        return;
    }

    let mask = ones::<L>(width);
    let mut out = out;
    for block in blocks.all() {
        let mut low = [L::ZERO; BLOCK];
        for (low, value) in low.iter_mut().zip(block) {
            *low = value.minus(base).and(mask);
        }

        write_bits(&Blocks::list(&low[..block.len()]), L::ZERO, width, out);
        out = &mut out[block.len() / 8 * width as usize..];
    }
}
