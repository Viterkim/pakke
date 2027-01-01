pub mod column;
pub mod inside;
pub mod pack;
pub mod plan;
pub mod read;
pub mod rows;
pub mod varints;
pub mod write;

pub use pack::Lane;

use crate::{Encode, Number, PakError, PakReason};

pub type Unit = [u64; 8];
pub const BLOCK: usize = 64;

#[derive(Clone, Copy)]
pub struct Slots {
    pub columns: usize,
    pub units: usize,
    pub groups: usize,
    pub texts: usize,
    pub streams: usize,
}
impl Slots {
    pub const NONE: Self = Self {
        columns: 0,
        units: 0,
        groups: 0,
        texts: 0,
        streams: 0,
    };
    pub const STREAM: Self = Self {
        columns: 1,
        units: LENGTH.units(),
        streams: 1,
        ..Self::NONE
    };
    pub const TEXT: Self = Self {
        columns: 1,
        units: LENGTH.units(),
        texts: 1,
        ..Self::NONE
    };
    pub const LIST: Self = Self {
        units: LENGTH.units(),
        ..Self::GROUP
    };
    pub const GROUP: Self = Self {
        columns: 1,
        groups: 1,
        ..Self::NONE
    };

    pub const fn sum(slots: &[Self]) -> Self {
        let mut sum = Self::NONE;
        let mut index = 0;
        while index < slots.len() {
            sum.columns += slots[index].columns;
            sum.units += slots[index].units;
            sum.groups += slots[index].groups;
            sum.texts += slots[index].texts;
            sum.streams += slots[index].streams;
            index += 1;
        }
        sum
    }

    pub const fn times(self, count: usize) -> Self {
        Self {
            columns: self.columns * count,
            units: self.units * count,
            groups: self.groups * count,
            texts: self.texts * count,
            streams: self.streams * count,
        }
    }

    pub const fn fits_row(self, count: usize) -> bool {
        self.columns * count <= ARRAY_COLUMNS
    }

    pub const fn only_numbers(self) -> bool {
        self.groups + self.texts + self.streams == 0
    }

    pub const fn array<T: Encode>(count: usize) -> Self {
        if T::BYTE {
            return Self::bytes(count);
        }
        if T::SLOTS.fits_row(count) {
            return T::SLOTS.times(count);
        }
        Self::GROUP
    }

    pub const fn bytes(count: usize) -> Self {
        match count {
            0..=4 => Self {
                columns: count,
                units: count,
                ..Self::NONE
            },
            5..=ARRAY_BYTES => Self {
                columns: count.div_ceil(8),
                units: 8 * count.div_ceil(8),
                ..Self::NONE
            },
            _ => Self::GROUP,
        }
    }

    pub const fn variants(variants: usize, groups: usize) -> Self {
        Self {
            groups,
            ..Self::number(Kind::tag(variants))
        }
    }

    pub const fn number(kind: Kind) -> Self {
        Self {
            columns: 1,
            units: kind.units(),
            ..Self::NONE
        }
    }
}

pub const ARRAY_COLUMNS: usize = 32;
pub const ARRAY_BYTES: usize = 8 * ARRAY_COLUMNS;

#[derive(Clone, Copy)]
pub struct Kind {
    pub bytes: u8,
    pub signed: bool,
    pub is_float: bool,
    pub span: u64,
    pub max_packed_bits: u8,
    pub what: What,
}
impl Kind {
    pub const fn unsigned(bytes: u8) -> Self {
        Self {
            bytes,
            signed: false,
            is_float: false,
            span: u64::MAX >> (64 - 8 * bytes),
            max_packed_bits: 7 * bytes,
            what: What::Number,
        }
    }

    pub const fn signed(bytes: u8) -> Self {
        Self {
            signed: true,
            ..Self::unsigned(bytes)
        }
    }

    pub const fn float(bytes: u8) -> Self {
        Self {
            is_float: true,
            max_packed_bits: if bytes == 8 { 52 } else { 24 },
            ..Self::unsigned(bytes)
        }
    }

    pub const fn tag(variants: usize) -> Self {
        let bytes = if variants <= 256 { 1 } else { 4 };
        Self {
            span: variants.saturating_sub(1) as u64,
            what: What::Variant,
            ..Self::unsigned(bytes)
        }
    }

    pub const fn longest(self) -> usize {
        match (self.is_float, self.bytes) {
            (true, bytes) => bytes as usize,
            (false, 1) => 1,
            (false, _) => crate::length_of(self.span),
        }
    }

    pub const fn units(self) -> usize {
        self.bytes as usize
    }

    pub const fn rows_size(self, count: usize) -> Option<usize> {
        match self.what {
            What::Bits => Some(count.div_ceil(8)),
            What::Bytes => Some(count * (64 - self.span.leading_zeros() as usize) / 8),
            What::HighHalf | What::Nothing => Some(0),
            What::Number | What::Variant | What::Bool | What::Char => {
                if self.is_float || self.bytes == 1 {
                    Some(count * self.bytes as usize)
                } else {
                    None
                }
            }
        }
    }

    #[cold]
    pub fn refuse(self, got: u64) -> PakError {
        let msg = match self.what {
            What::Number | What::Bytes | What::HighHalf => "number out of range",
            What::Variant => "unknown variant",
            What::Bool | What::Bits | What::Nothing => "a bool is 0 or 1",
            What::Char => "not a char",
        };
        PakError::invalid(msg, Some(got))
    }

    pub const fn lowest(self) -> u64 {
        if self.signed {
            u64::MAX << (8 * self.bytes - 1)
        } else {
            0
        }
    }
}

#[derive(Clone, Copy)]
pub enum What {
    Number,
    Variant,
    Bool,
    Char,
    Bits,
    Nothing,
    Bytes,
    HighHalf,
}

pub const CHUNK: usize = 4096;

pub const LENGTH: Kind = Kind::unsigned(4);

pub fn table_memory(units: usize) -> usize {
    TABLE_MEMORY + units * UNIT_MEMORY
}
pub const TABLE_MEMORY: usize = 512;
pub const GROUP_MEMORY: usize = 8;
pub const VARIANT_MEMORY: usize = 8;
pub const UNIT_MEMORY: usize = 2 * size_of::<Unit>();

pub fn length(length: u64) -> Result<usize, PakError> {
    usize::try_from(length).map_err(|_| PakReason::Truncated.into())
}

#[cold]
fn misplaced() -> PakError {
    PakError::invalid("the type doesn't match its columns", None)
}

pub type Columns = fn(&mut dyn Walk);

pub fn array_columns<T: Encode>(count: usize, walk: &mut dyn Walk) {
    if T::BYTE {
        return byte_columns(count, walk);
    }
    if T::SLOTS.fits_row(count) {
        for index in 0..count {
            match T::BITS {
                true if index % 8 != 0 => walk.number(Kind {
                    what: What::Nothing,
                    ..bool::KIND
                }),
                _ => T::columns(walk),
            }
        }
        return;
    }
    walk.repeat(count, Group::inside(T::ITEMS, T::items));
}

pub fn byte_columns(count: usize, walk: &mut dyn Walk) {
    match count {
        0..=4 => (0..count).for_each(|_| walk.number(Kind::unsigned(1))),
        5..=ARRAY_BYTES => {
            for remaining in (1..=count).rev().step_by(8) {
                walk.number(Kind {
                    bytes: 8,
                    what: What::Bytes,
                    ..Kind::unsigned(remaining.min(8) as u8)
                });
            }
        }
        _ => walk.repeat(count, Group::inside(u8::SLOTS, u8::items)),
    }
}

#[derive(Clone, Copy)]
pub struct Group {
    pub columns: Columns,
    pub slots: Slots,
    pub item: usize,
    pub levels: usize,
    pub counts: bool,
    pub is_entries: bool,
    pub packs_from: usize,
}
impl Group {
    pub const fn boxed<T: Encode>() -> Self {
        Self {
            columns: T::columns,
            slots: T::SLOTS,
            ..Self::list::<T>(crate::slot::<T>())
        }
    }

    pub const fn list<T: Encode>(item: usize) -> Self {
        Self {
            columns: T::items,
            slots: T::ITEMS,
            item,
            levels: crate::levels::<T>(),
            counts: !T::BYTE,
            is_entries: false,
            packs_from: T::MIN_ROWS,
        }
    }

    pub const fn entries<T: Encode>(item: usize) -> Self {
        Self {
            counts: true,
            is_entries: true,
            ..Self::list::<T>(item)
        }
    }

    pub const fn inside(slots: Slots, columns: Columns) -> Self {
        Self {
            columns,
            slots,
            item: 0,
            levels: 0,
            counts: false,
            is_entries: false,
            packs_from: usize::MAX,
        }
    }

    pub const fn variant(slots: Slots, columns: Columns) -> Self {
        Self {
            item: VARIANT_MEMORY,
            ..Self::inside(slots, columns)
        }
    }

    fn memory(&self, rows: usize) -> usize {
        self.item.saturating_mul(rows).saturating_add(GROUP_MEMORY)
    }
}

pub trait Walk {
    fn fields(&mut self, ty: &'static str, fields: &[(&'static str, Columns)]);

    fn number(&mut self, kind: Kind);

    fn text(&mut self);

    fn stream(&mut self);

    fn variants(&mut self, count: usize, groups: &[(usize, Slots, Columns)]);

    fn list(&mut self, items: Group);

    fn repeat(&mut self, count: usize, items: Group);
}

pub const BASE: u8 = 65;
// A base with 64 bits is never valid.
pub const VARINTS: u8 = BASE + 64;
// We never write 63 bits either, `round` makes it 64.
pub const REPEATS: u8 = BASE + 63;
pub const STEP: u8 = 130;
pub const SCALED: u8 = STEP + 64;
pub const FIVE: u8 = 195;
pub const THREE: u8 = 197;
pub const PATCH: u8 = 199;
pub const APART: u8 = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Bits,
    Steps,
    Digits { radix: u8, each: u8 },
    Patched { extra: u8 },
    Varints,
    Scaled { divisor: u64 },
    Repeats,
}
impl Mode {
    pub const FIVE: Self = Self::Digits { radix: 3, each: 5 };
    pub const THREE: Self = Self::Digits { radix: 6, each: 3 };

    pub fn bytes(self, width: u32, count: usize) -> Option<usize> {
        match self {
            Self::Bits | Self::Steps | Self::Patched { extra: _ } => {
                let whole = (count / 8).checked_mul(width as usize)?;
                whole.checked_add((count % 8 * width as usize).div_ceil(8))
            }
            Self::Digits { radix: _, each } => {
                let each = usize::from(each);
                Some(count / BLOCK * BLOCK.div_ceil(each) + (count % BLOCK).div_ceil(each))
            }
            Self::Varints | Self::Scaled { divisor: _ } | Self::Repeats => None,
        }
    }
}
