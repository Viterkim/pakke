pub mod column;
pub mod pack;
pub mod plan;
pub mod read;
pub mod write;

pub use pack::Lane;

use crate::{Encode, PakError, PakReason};

/// Room for 64 bytes, or 64 rows of a one byte column.
pub type Unit = [u64; 8];
pub const BLOCK: usize = 64;

/// What one row of a type takes up in a table.
#[derive(Clone, Copy)]
pub struct Slots {
    /// Everything counts as one that has a column of its own, or only a table.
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

    /// The items of a small array have their own columns, that way each one packs by itself.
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

    /// An array of bytes, as words when there's a few of them.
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

/// An array with more than this is a table of its items.
pub const ARRAY_COLUMNS: usize = 32;
/// Bytes go eight in a column.
pub const ARRAY_BYTES: usize = 8 * ARRAY_COLUMNS;

/// The numbers a column can hold.
#[derive(Clone, Copy)]
pub struct Kind {
    /// 1, 2, 4 or 8, the bytes in one of them.
    pub bytes: u8,
    pub signed: bool,
    /// How far the highest one is above the lowest one.
    pub span: u64,
    /// Wider than this and it's not worth packing.
    pub worth: u8,
    pub what: What,
}
impl Kind {
    pub const fn unsigned(bytes: u8) -> Self {
        Self {
            bytes,
            signed: false,
            span: u64::MAX >> (64 - 8 * bytes),
            worth: 7 * bytes,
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
            // An f64 often has a few bits it never uses, an f32 has them all in use.
            worth: if bytes == 8 { 52 } else { 24 },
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

    /// 64 of them take this many.
    pub const fn units(self) -> usize {
        self.bytes as usize
    }

    #[cold]
    pub fn refuse(self, got: u64) -> PakError {
        let msg = match self.what {
            What::Number => "number out of range",
            What::Variant => "unknown variant",
            What::Bool => "a bool is 0 or 1",
            What::Char => "not a char",
        };
        PakError::invalid(msg, Some(got))
    }

    /// The lowest one, as the bits it has in a u64.
    pub const fn lowest(self) -> u64 {
        if self.signed {
            u64::MAX << (8 * self.bytes - 1)
        } else {
            0
        }
    }
}

/// What to call them when one is out of range.
#[derive(Clone, Copy)]
pub enum What {
    Number,
    Variant,
    Bool,
    Char,
}

/// A longer list starts over with a new table every this many rows, so it stays in the cache.
pub const CHUNK: usize = 4096;

/// A longer list than this in a row won't fit a table, so the message goes without them.
pub const LENGTH: Kind = Kind::unsigned(4);

/// What a table needs besides what's read from it.
pub fn table_memory(units: usize) -> usize {
    TABLE_MEMORY + units * UNIT_MEMORY
}
pub const TABLE_MEMORY: usize = 512;
/// What a group takes in there, also when none of the rows have any.
pub const GROUP_MEMORY: usize = 8;
/// What a row of a variant takes on top of the row it's in. Nothing, but reading it takes time.
pub const VARIANT_MEMORY: usize = 8;
pub const UNIT_MEMORY: usize = 2 * size_of::<Unit>();

// More than there's room for is also more than there is.
pub fn length(length: u64) -> Result<usize, PakError> {
    usize::try_from(length).map_err(|_| PakReason::Truncated.into())
}

pub type Columns = fn(&mut dyn Walk);

/// The columns of an array, `items` when there's too many to have their own.
pub fn array_columns<T: Encode>(count: usize, walk: &mut dyn Walk) {
    if T::BYTE {
        return byte_columns(count, walk);
    }
    if T::SLOTS.fits_row(count) {
        for _ in 0..count {
            T::columns(walk);
        }
        return;
    }
    walk.repeat(count, Group::inside(T::ITEMS, T::items));
}

pub fn byte_columns(count: usize, walk: &mut dyn Walk) {
    match count {
        0..=4 => (0..count).for_each(|_| walk.number(Kind::unsigned(1))),
        5..=ARRAY_BYTES => {
            for left in (1..=count).rev().step_by(8) {
                walk.number(Kind {
                    bytes: 8,
                    ..Kind::unsigned(left.min(8) as u8)
                });
            }
        }
        _ => walk.repeat(count, Group::inside(u8::SLOTS, u8::items)),
    }
}

/// Rows of another type that belong to the rows we're in.
#[derive(Clone, Copy)]
pub struct Group {
    pub columns: Columns,
    /// How much room they need.
    pub slots: Slots,
    /// Memory each one needs, on top of the rows around them.
    pub item: usize,
    /// How much deeper they are, 0 when they sit inside the row.
    pub levels: usize,
}
impl Group {
    /// A list of arrays goes in one column, but in a box each of them is a row.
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
        }
    }

    pub const fn inside(slots: Slots, columns: Columns) -> Self {
        Self {
            columns,
            slots,
            item: 0,
            levels: 0,
        }
    }

    pub const fn variant(slots: Slots, columns: Columns) -> Self {
        Self {
            item: VARIANT_MEMORY,
            ..Self::inside(slots, columns)
        }
    }
}

/// Goes through the columns of a type in the order they're written.
pub trait Walk {
    fn fields(&mut self, ty: &'static str, fields: &[(&'static str, Columns)]);

    fn number(&mut self, kind: Kind);

    /// A length for each row, then all the text.
    fn text(&mut self);

    /// How many bytes a handwritten type took in all the rows, then those bytes.
    fn stream(&mut self);

    /// The tag of each row, then the ones with fields.
    fn variants(&mut self, count: usize, groups: &[(usize, Slots, Columns)]);

    /// A length for each row, then all the items.
    fn list(&mut self, items: Group);

    /// The same number of items in every row.
    fn repeat(&mut self, count: usize, items: Group);
}

// The first byte of a column. Up to 64 is just the width.
/// A number that gets added to all of them comes after it.
pub const BASE: u8 = 65;
/// The first number and the step come after it, the bits are what each step is off by.
pub const STEP: u8 = 130;
/// Five in each byte, for numbers under 3.
pub const FIVE: u8 = 195;
/// Three in each byte, for numbers under 6.
pub const THREE: u8 = 197;
/// A few of them don't fit the bits, what they're missing comes after.
pub const PATCH: u8 = 199;

/// How the numbers of a column sit in its bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Bits,
    Steps,
    Digits { radix: u8, each: u8 },
    Patched { extra: u8 },
}
impl Mode {
    pub const FIVE: Self = Self::Digits { radix: 3, each: 5 };
    pub const THREE: Self = Self::Digits { radix: 6, each: 3 };

    /// How many bytes `count` numbers take, `None` when that's more than anybody has.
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
        }
    }
}
