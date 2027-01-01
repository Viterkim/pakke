use super::{
    APART, BASE, BLOCK, FIVE, Kind, Lane, Mode, PATCH, REPEATS, SCALED, STEP, THREE, VARINTS, What,
    inside::Inside,
    pack::{round, write_raw},
    varints,
};
use crate::{Buffer, PakError, Writer, length_of, varint, weigh::seen};
use alloc::vec::Vec;
use core::array;

pub const MIN_PACK_ROWS: usize = 32;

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
    pub fn full(&self) -> impl Iterator<Item = &'a [L; BLOCK]> + use<'a, L> {
        seen(self.count / BLOCK * BLOCK);
        self.values
            .chunks(self.stride)
            .take(self.count / BLOCK)
            .filter_map(|chunk| chunk.first_chunk())
    }

    pub fn last(&self) -> &'a [L] {
        seen(self.count % BLOCK);
        let start = self.count / BLOCK * self.stride;
        self.values
            .get(start..)
            .and_then(|last| last.get(..self.count % BLOCK))
            .unwrap_or_default()
    }

    pub fn all(&self) -> impl Iterator<Item = &'a [L]> + use<'a, L> {
        self.full().map(|block| &block[..]).chain([self.last()])
    }
}

#[derive(Clone, Copy)]
pub struct Plan<L> {
    pub mode: Mode,
    pub width: u32,
    pub base: L,
    pub step: L,
    pub size: usize,
}
impl<L: Lane> Plan<L> {
    fn shortest(&self, count: usize, kind: Kind) -> usize {
        let largest = i128::from(match kind.signed {
            true => L::MAX.wide() >> 1,
            false => L::MAX.wide(),
        });
        let base = i128::from(self.base.wide());
        let range = i128::from(ones::<L>(self.width).wide());
        let (low, high) = match self.mode {
            Mode::Bits => (base, base + range),
            Mode::Steps => {
                let step = varint_value(self.step, true);
                let step = i128::from((step >> 1) as i64 ^ -((step & 1) as i64));
                let rows = count as i128;
                (
                    base + rows * step.min(0),
                    base + rows * (step + range).max(0),
                )
            }
            Mode::Digits { .. }
            | Mode::Patched { .. }
            | Mode::Varints
            | Mode::Scaled { .. }
            | Mode::Repeats => return 1,
        };
        if low < 0 || high > largest {
            return 1;
        }
        length_of(varint_value(L::narrow(low as u64), kind.signed))
    }

    pub fn smaller(self, other: Self) -> Self {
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
            Mode::Varints => VARINTS,
            Mode::Scaled { divisor: _ } => SCALED,
            Mode::Repeats => REPEATS,
        }
    }
}

fn varint_value<L: Lane>(value: L, signed: bool) -> u64 {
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
fn block_steps<L: Lane>(block: &[L; BLOCK], before: L) -> [L; BLOCK] {
    let mut steps = *block;
    steps[0] = steps[0].minus(before);
    for index in 1..BLOCK {
        steps[index] = block[index].minus(block[index - 1]);
    }
    steps
}

pub struct Planner<'b, 'a, L> {
    blocks: &'b Blocks<'a, L>,
    kind: Kind,
    sign: L,
}
impl<'b, 'a, L: Lane> Planner<'b, 'a, L> {
    pub fn new(blocks: &'b Blocks<'a, L>, kind: Kind) -> Self {
        let sign = if kind.signed { top() } else { L::ZERO };
        Self { blocks, kind, sign }
    }

    #[cfg_attr(fast, inline(always))]
    fn plan(&self, mode: Mode, width: u32, base: L, step: L) -> Plan<L> {
        let with_base = 1 + length_of(varint_value(base, self.kind.signed));
        let header = match mode {
            Mode::Bits | Mode::Digits { .. } if base == L::ZERO => 1,
            Mode::Bits | Mode::Digits { .. } => with_base,
            Mode::Steps => with_base + length_of(varint_value(step, true)),
            Mode::Patched { .. } => with_base + 1,
            Mode::Varints | Mode::Scaled { .. } | Mode::Repeats => 1,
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

    pub fn raw(&self) -> Plan<L> {
        let whole = 64 - self.kind.span.leading_zeros();
        self.plan(Mode::Bits, round(whole), L::ZERO, L::ZERO)
    }

    pub fn packed(&self, raw: Plan<L>) -> Plan<L> {
        let Some(first) = self.blocks.full().next() else {
            return self.partial_block(raw);
        };

        let mut best = match self.patch_repeated(first) {
            Some(plan) if plan.size <= self.blocks.count / 8 => return plan,
            Some(plan) => plan,
            None => raw,
        };

        let range = Range::of(first, self.sign);
        let step = if L::BITS > 8 {
            let steps = block_steps(first, first[0].plus(first[0]).minus(first[1]));
            Some(Range::of(&steps, top()))
        } else {
            None
        };

        let max_width = u32::from(self.kind.max_packed_bits);
        let step = step.filter(|step| step.width() <= max_width);
        let try_steps = |width: u32| {
            let step = step.filter(|step| step.width() + 2 <= width)?;
            self.steps(step, first[0], width - 2)
        };
        if let Some(steps) = try_steps(range.width()) {
            return best.smaller(steps);
        }

        let widest = range.low == L::ZERO && range.high.wide() == self.kind.span;
        let range = if widest || range.width() > max_width {
            range
        } else {
            range.extend(self.sign, self.blocks.last(), || {
                self.blocks.full().copied()
            })
        };
        let bits = if range.width() > max_width {
            raw
        } else {
            self.bits(range)
        };

        if let Some(steps) = try_steps(bits.width) {
            return best.smaller(steps);
        }

        best = best.smaller(bits);
        if let Some(patched) = self.patch_outliers(first, range, bits.width) {
            best = best.smaller(patched);
        }

        if best.width > max_width || best.size >= raw.size {
            return raw;
        }
        best
    }

    fn partial_block(&self, raw: Plan<L>) -> Plan<L> {
        let values = self.blocks.last();
        let mut best = self.bits(Range::of(values, self.sign));
        if best.width == 0 && best.mode == Mode::Bits {
            return best;
        }

        let is_random = matches!(self.kind.what, What::Bytes) && best.width == L::BITS;
        if L::BITS > 8 && values.len() > 2 && best.width > 2 && !is_random {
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

        if best.width > self.kind.max_packed_bits.into() || best.size >= raw.size {
            return raw;
        }
        best
    }

    fn bits(&self, range: Range<L>) -> Plan<L> {
        let Range { low, high } = range;
        let base = low.flip(self.sign);
        let mut best = self.plan(Mode::Bits, range.width(), base, L::ZERO);

        let nonnegative = low >= self.sign;
        let max = high.minus(self.sign);
        if nonnegative && base != L::ZERO {
            let zero = self.plan(Mode::Bits, round(bits(max)), L::ZERO, L::ZERO);
            best = zero.smaller(best);
        }

        if L::BITS == 8 {
            let digits = match high.minus(low).wide() {
                2 => Some((Mode::FIVE, 2)),
                4 | 5 => Some((Mode::THREE, 5)),
                _ => None,
            };
            if let Some((mode, max_digit)) = digits {
                let base = if nonnegative && max.wide() <= max_digit {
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
    fn steps(&self, first: Range<L>, start: L, max_width: u32) -> Option<Plan<L>> {
        let before = start.minus(first.low.flip(top()));

        let blocks = || {
            self.blocks.full().scan(before, |before, block| {
                let steps = block_steps(block, *before);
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
        (width <= max_width).then(|| self.plan(Mode::Steps, width, start, range.low.flip(top())))
    }

    #[inline(never)]
    fn patch_repeated(&self, first: &[L; BLOCK]) -> Option<Plan<L>> {
        let [a, b, c] = [first[0], first[BLOCK / 3], first[BLOCK * 2 / 3]];
        let base = if a == b || a == c {
            a
        } else if b == c {
            b
        } else {
            return None;
        };

        self.patched(0, base)
    }

    #[inline(never)]
    fn patch_outliers(&self, first: &[L; BLOCK], range: Range<L>, width: u32) -> Option<Plan<L>> {
        if width < 4 {
            return None;
        }

        let base = if range.low >= self.sign && bits(range.high.minus(self.sign)) <= width {
            L::ZERO
        } else {
            range.low.flip(self.sign)
        };
        let quarter = ones::<L>(width - 2);
        let mut outliers = L::ZERO;
        for value in first {
            outliers = outliers.plus(L::narrow((value.minus(base) > quarter).into()));
        }
        if outliers.wide() > BLOCK as u64 / 8 {
            return None;
        }

        let mut widths = [0_u32; 65];
        for value in first {
            widths[bits(value.minus(base)) as usize] += 1;
        }

        let mut min_cost = u32::MAX;
        let mut best_width = 0;
        let mut patches = 0;
        for low in (1..width).rev() {
            patches += widths[low as usize + 1];
            let extra = 8 + 7 * (width - low).div_ceil(7);
            let cost = BLOCK as u32 * low + patches * extra;
            if round(low) == low && cost < min_cost {
                min_cost = cost;
                best_width = low;
            }
        }

        self.patched(best_width, base)
    }

    #[inline(never)]
    fn patched(&self, width: u32, base: L) -> Option<Plan<L>> {
        let count = self.blocks.count;
        let mut patches = 0;
        let mut high_bits = L::ZERO;
        let mut seen = 0;

        for block in self.blocks.full() {
            let mut block_patches = L::ZERO;
            for &value in block {
                let patch = patch_bits(value, base, width);
                high_bits = high_bits.or(patch);
                block_patches = block_patches.plus(L::narrow((patch != L::ZERO).into()));
            }

            patches += block_patches.wide() as usize;
            seen += BLOCK;
            if patches > 4 + seen / 8 {
                return None;
            }
        }
        for &value in self.blocks.last() {
            let patch = patch_bits(value, base, width);
            high_bits = high_bits.or(patch);
            patches += usize::from(patch != L::ZERO);
        }

        if patches == 0 {
            return Some(self.plan(Mode::Bits, width, base, L::ZERO));
        }

        let extra = 64 - ((high_bits.wide() >> width) - 1).leading_zeros();
        let fits = extra + usize::BITS - count.leading_zeros() <= 64;
        let extra = if fits { extra as u8 } else { APART };
        let size = patches_length(self.blocks, width, base, extra);
        let mut plan = self.plan(Mode::Patched { extra }, width, base, L::ZERO);
        plan.size += size + length_of(size as u64);
        Some(plan)
    }
}

// Exactly what `write_patches` writes, without the size in front.
#[inline(never)]
pub fn patches_length<L: Lane>(blocks: &Blocks<'_, L>, width: u32, base: L, extra: u8) -> usize {
    let (mut size, mut row, mut next) = (0, 0, 0);
    for block in blocks.all() {
        for group in block.chunks(8) {
            let patches = |&value: &L| patch_bits(value, base, width) != L::ZERO;
            if group.iter().any(patches) {
                for (index, &value) in group.iter().enumerate() {
                    let patch = patch_bits(value, base, width);
                    if patch == L::ZERO {
                        continue;
                    }

                    let skipped = (row + index - next) as u64;
                    let more = (patch.wide() >> width) - 1;
                    size += match extra {
                        APART => length_of(skipped) + length_of(more),
                        extra => length_of(skipped << extra | more),
                    };
                    next = row + index + 1;
                }
            }
            row += group.len();
        }
    }
    size
}

#[cfg_attr(fast, inline(always))]
fn patch_bits<L: Lane>(value: L, base: L, width: u32) -> L {
    if width == 0 {
        value.flip(base)
    } else {
        value.minus(base).and(L::MAX.minus(ones(width)))
    }
}

struct Choice<L> {
    plan: Plan<L>,
    raw: Plan<L>,
    rows: Option<usize>,
    inside: Option<Inside<L>>,
}
impl<L: Lane> Choice<L> {
    fn uncounted(blocks: &Blocks<'_, L>, kind: Kind) -> Self {
        let planner = Planner::new(blocks, kind);
        let raw = planner.raw();
        let mut choice = Self {
            plan: planner.packed(raw).smaller(raw),
            raw,
            rows: kind.rows_size(blocks.count),
            inside: None,
        };

        if let Some((inside, mode, size)) = Inside::of(blocks, kind, choice.plan.size) {
            choice.plan = Plan { mode, size, ..raw };
            choice.inside = Some(inside);
        }
        choice
    }

    fn of(blocks: &Blocks<'_, L>, kind: Kind) -> Self {
        let choice = Self::uncounted(blocks, kind);
        if choice.rows.is_some() || choice.is_shorter(blocks, kind) {
            return choice;
        }
        Self {
            rows: varints::size(blocks, kind.signed, choice.plan.size),
            ..choice
        }
    }

    fn is_shorter(&self, blocks: &Blocks<'_, L>, kind: Kind) -> bool {
        let Plan { size, .. } = self.plan;
        size <= blocks.count * self.plan.shortest(blocks.count, kind)
            || varints::takes_enough(blocks, kind.signed, size)
    }

    fn with_varints(self, kind: Kind) -> Self {
        let Some(rows) = self.rows.filter(|_| kind.rows_size(0).is_none()) else {
            return self;
        };
        let varints = Plan {
            mode: Mode::Varints,
            width: 0,
            size: 1 + length_of(rows as u64) + rows,
            ..self.raw
        };
        Self {
            plan: self.plan.smaller(varints),
            ..self
        }
    }

    fn rows_at_least(&self, count: usize, kind: Kind) -> usize {
        let shortest = || count * self.plan.shortest(count, kind);
        self.rows.unwrap_or_else(|| self.plan.size.max(shortest()))
    }

    fn write(&self, blocks: &Blocks<'_, L>, kind: Kind, writer: &mut Writer) {
        let plan = &self.plan;
        if writer.count_only {
            writer.skipped += plan.size;
            return;
        }

        let bytes = &mut writer.bytes;
        if let (Mode::Varints, Some(rows)) = (plan.mode, self.rows) {
            bytes.push(plan.header());
            varint(bytes, rows as u64);
            varints::write(blocks, kind.signed, usize::MAX, bytes);
            return;
        }
        if let (Mode::Scaled { .. } | Mode::Repeats, Some(inside)) = (plan.mode, &self.inside) {
            return inside.write(plan.header(), bytes);
        }
        write_planned(blocks, kind, plan, bytes);
    }
}

#[derive(Clone, Copy)]
pub struct OneList {
    pub rows: usize,
    pub packs: bool,
    pub skips: usize,
}

#[derive(Default)]
pub struct Split {
    pub lists: Vec<OneList>,
    pub packs: bool,
}
impl Split {
    pub fn push(&mut self, list: OneList) {
        if list.rows == 0 {
            return;
        }
        self.packs |= list.packs;

        match self.lists.last_mut() {
            Some(last) if !last.packs && !list.packs && last.skips == list.skips => {
                last.rows += list.rows;
            }
            _ => self.lists.push(list),
        }
    }
}

pub const SPLITS: usize = 3;

const SHORTEST: usize = 2;

pub fn write_numbers<L: Lane>(
    blocks: &Blocks<'_, L>,
    kind: Kind,
    splits: &[Split],
    writer: &mut Writer,
) {
    if blocks.count == 0 {
        return;
    }

    let choice = Choice::of(blocks, kind).with_varints(kind);
    choice.write(blocks, kind, writer);

    let in_rows = choice.rows_at_least(blocks.count, kind);
    writer.sizes.in_rows += in_rows;
    let mut splits = splits.iter();
    let mut size = in_rows;
    for total in &mut writer.sizes.alone {
        size = match splits.next() {
            Some(split) if split.packs => alone(blocks, kind, &split.lists, choice.plan.size),
            Some(_) => in_rows,
            None => size,
        };
        *total += size;
    }
}

#[inline(never)]
fn alone<L: Lane>(blocks: &Blocks<'_, L>, kind: Kind, lists: &[OneList], size: usize) -> usize {
    seen(lists.len());
    let least = SHORTEST * lists.iter().filter(|list| list.packs).count();
    if least >= size {
        return least;
    }

    let all;
    let mut values = match blocks.stride {
        BLOCK => blocks.values,
        _ => {
            all = blocks.all().collect::<Vec<_>>().concat();
            &all
        }
    };
    let mut total = 0;
    for &OneList { rows, packs, .. } in lists {
        let Some((list, more)) = values.split_at_checked(rows) else {
            break;
        };
        values = more;
        let list = Blocks::list(list);
        total += match kind.rows_size(rows) {
            _ if packs => Choice::uncounted(&list, kind).plan.size,
            Some(size) => size,
            None => varints::size(&list, kind.signed, usize::MAX).unwrap_or(0),
        };
    }
    total
}

pub fn write_list<L: Lane>(
    blocks: &Blocks<'_, L>,
    kind: Kind,
    rows: usize,
    writer: &mut Writer,
) -> Result<bool, PakError> {
    let choice = Choice::uncounted(blocks, kind);
    let size = choice.plan.size;
    if let Some(in_rows) = choice.rows {
        if size > in_rows {
            return Ok(false);
        }
    } else if !choice.is_shorter(blocks, kind) {
        let start = writer.bytes.len();
        let is_written = if writer.count_only {
            varints::size(blocks, kind.signed, size).map(|varints| {
                writer.count(rows, false)?;
                writer.skipped += varints;
                Ok(())
            })
        } else {
            writer.count(rows, false)?;
            varints::write(blocks, kind.signed, size, &mut writer.bytes).map(|_| Ok(()))
        };
        if let Some(result) = is_written {
            return result.map(|()| true);
        }
        writer.bytes.truncate(start);
    }

    writer.count(rows, true)?;
    choice.write(blocks, kind, writer);
    Ok(true)
}

pub fn write_planned<L: Lane>(
    blocks: &Blocks<'_, L>,
    kind: Kind,
    plan: &Plan<L>,
    bytes: &mut Buffer,
) {
    let raw = plan.mode == Mode::Bits && plan.width == L::BITS;
    if raw && blocks.stride == BLOCK && cfg!(target_endian = "little") {
        bytes.push(plan.header());
        bytes.extend_from_slice(bytemuck::cast_slice(&blocks.values[..blocks.count]));
        return;
    }

    // Pack the last group of 8 in full, plus 8 spare bytes for the last store.
    let room = plan.width as usize + 8;
    let size = plan.mode.bytes(plan.width, blocks.count).unwrap_or(0);

    if bytes.capacity() - bytes.len() < size.saturating_add(room) {
        bytes.reserve(plan.size.saturating_add(room));
    }
    bytes.push(plan.header());

    let base = varint_value(plan.base, kind.signed);
    match plan.mode {
        Mode::Bits | Mode::Digits { .. } => {
            if base != 0 {
                varint(bytes, base);
            }
        }
        Mode::Steps => {
            varint(bytes, base);
            varint(bytes, varint_value(plan.step, true));
        }
        Mode::Patched { extra } => {
            varint(bytes, base);
            bytes.push(extra);
        }
        Mode::Varints | Mode::Scaled { .. } | Mode::Repeats => {}
    }

    if let Mode::Bits | Mode::Steps = plan.mode {
        if plan.width == 0 {
            return;
        }
        if blocks.count < MIN_PACK_ROWS && !raw {
            return write_scalar(blocks.last(), plan, bytes);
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
        Mode::Varints | Mode::Scaled { .. } | Mode::Repeats => {}
    }
    bytes.truncate(start + size);

    if let Mode::Patched { extra } = plan.mode {
        write_patches(blocks, plan.width, plan.base, extra, bytes);
    }
}

#[inline(never)]
pub fn write_bits<L: Lane>(blocks: &Blocks<'_, L>, base: L, width: u32, out: &mut [u8]) {
    #[inline(never)]
    fn pack<L: Lane, S: Lane>(blocks: &Blocks<'_, L>, base: L, width: u32, mut out: &mut [u8]) {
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
        1..=8 => pack::<L, u8>(blocks, base, width, out),
        9..=16 if L::BITS > 8 => pack::<L, u16>(blocks, base, width, out),
        17..=32 if L::BITS > 16 => pack::<L, u32>(blocks, base, width, out),
        _ if L::BITS > 32 => pack::<L, u64>(blocks, base, width, out),
        _ => {}
    }
}

fn write_scalar<L: Lane>(values: &[L], plan: &Plan<L>, bytes: &mut Buffer) {
    let steps = plan.mode == Mode::Steps;
    let mut previous = plan.base.minus(plan.step);

    let mut word = 0;
    let mut used = 0;
    for &value in values {
        let off = value.minus(previous).minus(plan.step).wide();
        if steps {
            previous = value;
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

fn write_steps<L: Lane>(blocks: &Blocks<'_, L>, plan: &Plan<L>, mut out: &mut [u8]) {
    let mut before = plan.base.minus(plan.step);

    for block in blocks.full() {
        let off = block_steps(block, before);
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

pub fn write_patches<L: Lane>(
    blocks: &Blocks<'_, L>,
    width: u32,
    base: L,
    extra: u8,
    bytes: &mut Buffer,
) {
    let length = bytes.len();
    bytes.push(0);

    let mut row = 0;
    let mut next = 0;
    for block in blocks.all() {
        let mut patches = [L::ZERO; BLOCK];
        for (patch, &value) in patches.iter_mut().zip(block) {
            *patch = patch_bits(value, base, width);
        }

        for group in patches.as_chunks::<8>().0 {
            if group.iter().fold(L::ZERO, |any, &patch| any.or(patch)) != L::ZERO {
                for (index, &patch) in group.iter().enumerate() {
                    if patch != L::ZERO {
                        let skipped = (row + index - next) as u64;
                        let more = (patch.wide() >> width) - 1;
                        if extra == APART {
                            varint(bytes, skipped);
                            varint(bytes, more);
                        } else {
                            varint(bytes, skipped << extra | more);
                        }
                        next = row + index + 1;
                    }
                }
            }
            row += group.len();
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

fn write_low_bits<L: Lane>(blocks: &Blocks<'_, L>, base: L, width: u32, mut out: &mut [u8]) {
    if width == 0 {
        return;
    }

    let mask = ones::<L>(width);
    for block in blocks.all() {
        let mut low = [L::ZERO; BLOCK];
        for (low, value) in low.iter_mut().zip(block) {
            *low = value.minus(base).and(mask);
        }

        write_bits(&Blocks::list(&low[..block.len()]), L::ZERO, width, out);
        out = &mut out[block.len() / 8 * width as usize..];
    }
}
