use super::{
    BASE, BLOCK, FIVE, Kind, Lane, Mode, PATCH, STEP, THREE,
    pack::{round, write_raw},
};
use crate::{Buffer, Writer, length_of, varint};
use core::array;

pub const FEW: usize = 32;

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

#[derive(Clone, Copy)]
struct Plan<L> {
    mode: Mode,
    width: u32,
    base: L,
    step: L,
    size: usize,
}
impl<L: Lane> Plan<L> {
    fn smaller(self, other: Self) -> Self {
        if other.size < self.size { other } else { self }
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

fn top<L: Lane>() -> L {
    L::narrow(1 << (L::BITS - 1))
}

/// Both have the sign bit flipped, so the negative numbers are the low ones.
#[derive(Clone, Copy)]
struct Range<L> {
    low: L,
    high: L,
}
impl<L: Lane> Range<L> {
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

    /// The range can come out wider than the numbers are. Checking that they fit the bits of the first
    /// block is a lot cheaper than finding the exact one.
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
    sign: L,
}
impl<'b, 'a, L: Lane> Planner<'b, 'a, L> {
    fn new(blocks: &'b Blocks<'a, L>, kind: Kind) -> Self {
        let sign = if kind.signed { top() } else { L::ZERO };
        Self { blocks, kind, sign }
    }

    #[cfg_attr(fast, inline(always))]
    fn plan(&self, mode: Mode, width: u32, base: L, step: L) -> Plan<L> {
        let with_base = 1 + length_of(signless(base, self.kind.signed));
        let header = match mode {
            Mode::Bits | Mode::Digits { .. } if base == L::ZERO => 1,
            Mode::Bits | Mode::Digits { .. } => with_base,
            Mode::Steps => with_base + length_of(signless(step, true)),
            Mode::Patched { .. } => with_base + 3,
        };
        let data = mode
            .bytes(width, self.blocks.count)
            .unwrap_or(usize::MAX - header);

        Plan {
            mode,
            width,
            base,
            step,
            size: header + data,
        }
    }

    fn raw(&self) -> Plan<L> {
        let whole = 64 - self.kind.span.leading_zeros();
        self.plan(Mode::Bits, round(whole), L::ZERO, L::ZERO)
    }

    fn packed(&self, raw: Plan<L>) -> Plan<L> {
        let Some(first) = self.blocks.full().next() else {
            return self.few(raw);
        };

        let mut best = match self.mostly_one(first) {
            Some(plan) if plan.size <= self.blocks.count / 8 => return plan,
            Some(plan) => plan,
            None => raw,
        };

        let range = Range::of(first, self.sign);
        let step = if L::BITS > 8 {
            let steps = steps(first, first[0].plus(first[0]).minus(first[1]));
            Some(Range::of(&steps, top()))
        } else {
            None
        };

        let step = step.filter(|step| step.width() <= self.kind.worth.into());
        let try_steps = |width: u32| {
            let step = step.filter(|step| step.width() + 2 <= width)?;
            self.steps(step, first[0], width - 2)
        };
        if let Some(steps) = try_steps(range.width()) {
            return best.smaller(steps);
        }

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

        if let Some(steps) = try_steps(bits.width) {
            return best.smaller(steps);
        }

        best = best.smaller(bits);
        if let Some(patched) = self.mostly_small(first, range, bits.width) {
            best = best.smaller(patched);
        }

        if best.width > self.kind.worth.into() || best.size >= raw.size {
            return raw;
        }
        best
    }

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
                best = best.smaller(steps);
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

        let nonnegative = low >= self.sign;
        let above = high.minus(self.sign);
        if nonnegative && base != L::ZERO {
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
                let base = if nonnegative && above.wide() <= most {
                    L::ZERO
                } else {
                    base
                };
                best = best.smaller(self.plan(mode, 0, base, L::ZERO));
            }
        }
        best
    }

    #[inline(never)]
    fn steps(&self, first: Range<L>, start: L, most: u32) -> Option<Plan<L>> {
        let before = start.minus(first.low.flip(top()));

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

    #[inline(never)]
    fn mostly_small(&self, first: &[L; BLOCK], range: Range<L>, width: u32) -> Option<Plan<L>> {
        if width < 4 {
            return None;
        }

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

/// With width 0 this is the xor with the base, `Patches::apply` flips it back.
#[cfg_attr(fast, inline(always))]
fn above<L: Lane>(value: L, base: L, width: u32) -> L {
    if width == 0 {
        value.flip(base)
    } else {
        value.minus(base).and(L::MAX.minus(ones(width)))
    }
}

pub fn write_numbers<L: Lane>(blocks: &Blocks<'_, L>, kind: Kind, writer: &mut Writer) {
    if blocks.count == 0 {
        return;
    }

    // `max_len` counts on a column never being longer than the raw one.
    let planner = Planner::new(blocks, kind);
    let raw = planner.raw();
    let plan = planner.packed(raw).smaller(raw);
    if writer.skips {
        match plan.mode {
            Mode::Bits | Mode::Steps | Mode::Digits { .. } => {
                writer.skipped += plan.size;
                return;
            }
            Mode::Patched { .. } => (),
        }
    }

    let bytes = &mut writer.bytes;
    let start = bytes.len();
    write_planned(blocks, kind, &plan, bytes);

    // The size of the patches is a guess, so this can still end up longer than raw.
    if bytes.len() - start > raw.size {
        bytes.truncate(start);
        write_planned(blocks, kind, &raw, bytes);
    }
}

fn write_planned<L: Lane>(blocks: &Blocks<'_, L>, kind: Kind, plan: &Plan<L>, bytes: &mut Buffer) {
    let raw = plan.mode == Mode::Bits && plan.width == L::BITS;
    if raw && blocks.stride == BLOCK && cfg!(target_endian = "little") {
        bytes.push(plan.header());
        bytes.extend_from_slice(bytemuck::cast_slice(&blocks.values[..blocks.count]));
        return;
    }

    // Packing writes 8 bytes past the end, and the last eight numbers go out whole.
    let room = plan.width as usize + 8;
    let size = plan.mode.bytes(plan.width, blocks.count).unwrap_or(0);

    // The guess for the patches can be thousands of bytes too many, so it only counts when the buffer
    // has to grow anyway.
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
            bytes.push(extra);
        }
    }

    if let Mode::Bits | Mode::Steps = plan.mode {
        if plan.width == 0 {
            return;
        }
        if blocks.count < FEW && !raw {
            return write_few(blocks.last(), plan, bytes);
        }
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
        Mode::Bits => write_bits(blocks, plan.base, plan.width, out),
        Mode::Patched { .. } => write_low_bits(blocks, plan.base, plan.width, out),
        Mode::Steps => write_steps(blocks, plan, out),
        Mode::Digits { .. } if L::BITS > 8 => {}
        Mode::Digits { radix: 3, each: _ } => write_digits::<L, 5>(blocks, plan.base, 3, out),
        Mode::Digits { radix, each: _ } => write_digits::<L, 3>(blocks, plan.base, radix, out),
    }
    bytes.truncate(start + size);

    if let Mode::Patched { extra } = plan.mode {
        write_patches(blocks, plan, extra, bytes);
    }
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

fn write_digits<L: Lane, const EACH: usize>(
    blocks: &Blocks<'_, L>,
    base: L,
    radix: u8,
    out: &mut [u8],
) {
    let size = BLOCK.div_ceil(EACH);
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

fn write_patches<L: Lane>(blocks: &Blocks<'_, L>, plan: &Plan<L>, extra: u8, bytes: &mut Buffer) {
    let Plan { width, base, .. } = *plan;
    let length = bytes.len();
    bytes.push(0);

    let mut row = 0;
    let mut next = 0;
    for block in blocks.all() {
        let mut missing = [L::ZERO; BLOCK];
        for (missing, &value) in missing.iter_mut().zip(block) {
            *missing = above(value, base, width);
        }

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
