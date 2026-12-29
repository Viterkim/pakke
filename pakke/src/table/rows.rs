use super::{
    BLOCK, Columns, Group, Kind, LENGTH, Lane, Slots, Unit, Walk, What,
    plan::Blocks,
    varints,
    write::{Table, Text},
};
use crate::length_of;

pub fn length(table: &Table, columns: Columns) -> usize {
    Rows::of(table, columns).length
}

struct Rows<'a> {
    table: &'a Table,
    stride: usize,
    unit: usize,
    group: usize,
    text: usize,
    stream: usize,
    length: usize,
    is_bits: bool,
}
impl<'a> Rows<'a> {
    fn of(table: &'a Table, columns: Columns) -> Self {
        let mut rows = Self {
            table,
            stride: table.units.len() / table.rows.div_ceil(BLOCK).max(1),
            unit: 0,
            group: 0,
            text: 0,
            stream: 0,
            length: 0,
            is_bits: false,
        };
        if table.rows > 0 {
            columns(&mut rows);
        }
        rows
    }

    fn lanes<L: Lane>(&self, unit: usize) -> Blocks<'_, L> {
        let lanes = size_of::<Unit>() / size_of::<L>();
        let units = self.table.units.get(unit..).unwrap_or_default();
        Blocks {
            values: bytemuck::cast_slice(units),
            stride: self.stride * lanes,
            count: self.table.rows,
        }
    }

    fn sum<L: Lane>(&self, unit: usize, length: impl Fn(L) -> usize) -> usize {
        let blocks = self.lanes::<L>(unit);
        blocks
            .all()
            .map(|block| block.iter().map(|&value| length(value)).sum::<usize>())
            .sum()
    }

    fn varints<L: Lane>(&self, kind: Kind) -> usize {
        varints::size(&self.lanes::<L>(self.unit), kind.signed, usize::MAX).unwrap_or(usize::MAX)
    }

    fn child(&mut self, columns: Columns) -> (usize, bool) {
        self.group += 1;
        let Some(Some(table)) = self.table.groups.get(self.group - 1) else {
            return (0, false);
        };
        let rows = Rows::of(table, columns);
        (rows.length, rows.is_bits)
    }
}
impl Walk for Rows<'_> {
    fn fields(&mut self, _: &'static str, fields: &[(&'static str, Columns)]) {
        for (_, columns) in fields {
            columns(self);
        }
    }

    fn number(&mut self, kind: Kind) {
        let count = self.table.rows;
        self.length += match kind.what {
            What::Bits => {
                self.is_bits = true;
                0
            }
            What::HighHalf => {
                let low = self.lanes::<u64>(self.unit - kind.units());
                let high = self.lanes::<u64>(self.unit);
                let pairs = low.all().flatten().zip(high.all().flatten());
                pairs
                    .filter(|&(_, &high)| high != 0)
                    .map(|(&low, &high)| {
                        let bits = 128 - high.leading_zeros() as usize;
                        bits.div_ceil(7) - length_of(low)
                    })
                    .sum()
            }
            What::Variant if kind.bytes == 1 && kind.span > 127 => {
                self.sum::<u8>(self.unit, |tag| 1 + usize::from(tag > 127))
            }
            What::Number
            | What::Variant
            | What::Bool
            | What::Char
            | What::Bytes
            | What::Nothing => match (kind.rows_size(count), kind.bytes) {
                (Some(size), _) => size,
                (None, 2) => self.varints::<u16>(kind),
                (None, 4) => self.varints::<u32>(kind),
                (None, _) => self.varints::<u64>(kind),
            },
        };
        self.unit += kind.units();
    }

    fn text(&mut self) {
        self.number(LENGTH);
        self.length += self.table.texts.get(self.text).map_or(0, Text::len);
        self.text += 1;
    }

    fn stream(&mut self) {
        self.number(LENGTH);
        let stream = self.table.streams.get(self.stream);
        self.length += stream.map_or(0, |stream| stream.position());
        self.stream += 1;
    }

    fn variants(&mut self, count: usize, groups: &[(usize, Slots, Columns)]) {
        self.number(Kind::tag(count));
        for &(_, _, columns) in groups {
            self.length += self.child(columns).0;
        }
    }

    fn list(&mut self, items: Group) {
        let counts = self.unit;
        self.unit += LENGTH.units();
        self.length += self.sum::<u32>(counts, |count| length_of(2 * u64::from(count)));

        let (length, is_bits) = self.child(items.columns);
        self.length += length;
        if is_bits {
            let each = if items.is_entries { 1 } else { 8 };
            self.length += self.sum::<u32>(counts, |count| count.div_ceil(each) as usize);
        }
    }

    fn repeat(&mut self, count: usize, items: Group) {
        let (length, is_bits) = self.child(items.columns);
        self.length += length;
        if is_bits {
            self.length += self.table.rows * count.div_ceil(8);
        }
    }
}
