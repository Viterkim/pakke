use super::{
    Encode, MEMORY_PER_BYTE, MaxLen, PakError, Reader,
    encode::length_of,
    slot,
    table::{ARRAY_COLUMNS, CHUNK},
};

/// The most bytes a message of this type can have, with every number at its longest and every list full. It's a const
/// fn, so you can use it for the size of a buffer.
///
/// When something in there has no limit it doesn't compile, and the error says which field that is. A handwritten type
/// or one that holds itself needs a `#[pak(max_len = ..)]` on the type you send. For two types that hold each other
/// rustc only says `cycle detected`, also with a limit.
pub const fn max_len<T: Encode>() -> usize {
    const { longest::<T>() }
}

#[track_caller]
const fn longest<T: Encode>() -> usize {
    let most = T::MOST;
    let items = match (most.item, T::MAX_ITEMS) {
        (0, _) => 0,
        (_, usize::MAX) => usize::MAX,
        (item, items) => item.saturating_mul(items),
    };

    let bytes = padded(most.bytes, most.memory).saturating_add(items);
    match (lower(bytes, T::MAX_BYTES), most.open, most.open_count) {
        (usize::MAX, Some(open), _) => open.fail("max_len"),
        (usize::MAX, None, Some(open)) if T::MAX_ITEMS == usize::MAX => open.fail("max_items"),
        (usize::MAX, ..) => panic!("all the limits in this type together are more than a usize"),
        (bytes, ..) => bytes,
    }
}

#[derive(Clone, Copy)]
pub struct Open {
    field: Option<&'static str>,
    takes_max: bool,
}
impl Open {
    const HERE: Self = Self {
        field: None,
        takes_max: true,
    };

    const fn inside(open: Option<Self>) -> Option<Self> {
        match open {
            Some(Self { field: None, .. }) => Some(Self {
                field: None,
                takes_max: false,
            }),
            open => open,
        }
    }

    const fn named(open: Option<Self>, name: &'static str) -> Option<Self> {
        match open {
            Some(Self {
                field: None,
                takes_max,
            }) => Some(Self {
                field: Some(name),
                takes_max,
            }),
            open => open,
        }
    }

    const fn first(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        if a.is_some() { a } else { b }
    }

    #[track_caller]
    const fn fail(self, limit: &str) -> ! {
        let Some(field) = self.field else {
            panic!(
                "this type has no limit, put it in a struct with a `#[pak(max_len = ..)]` on that"
            );
        };
        if self.takes_max {
            fail(&[
                field,
                " has no limit, put a `#[pak(max_len = ..)]` on it or on the type you send",
            ]);
        }
        fail(&[
            "nothing limits what's in ",
            field,
            ", put a `#[pak(",
            limit,
            " = ..)]` on the type you send",
        ])
    }
}

#[track_caller]
const fn fail(parts: &[&str]) -> ! {
    let mut text = [0; 1024];
    let mut length = 0;
    let mut part = 0;
    while part < parts.len() {
        let bytes = parts[part].as_bytes();
        let mut index = 0;
        while index < bytes.len() && length < text.len() {
            text[length] = bytes[index];
            length += 1;
            index += 1;
        }
        part += 1;
    }

    match str::from_utf8(text.split_at(length).0) {
        Ok(text) => panic!("{}", text),
        Err(_) => panic!("a field with a very long name has no limit"),
    }
}

#[derive(Clone, Copy)]
pub struct Most {
    pub bytes: usize,
    pub item: usize,
    pub memory: usize,
    /// Every column in a table starts with a byte that says how it's packed, so these count too.
    pub columns: usize,
    pub open: Option<Open>,
    pub open_count: Option<Open>,
}
impl Most {
    pub const NOTHING: Self = Self {
        bytes: 0,
        item: 0,
        memory: 0,
        columns: 0,
        open: None,
        open_count: None,
    };
    pub const UNLIMITED: Self = Self::text(usize::MAX).inside();

    /// For types that hold each other. rustc looks at a `T::MOST` right away, also when nobody asks for it, and that
    /// never ends. It doesn't look into a call.
    pub const fn of<T: Encode>() -> Self {
        T::MOST
    }

    pub const fn within<T: MaxLen>(max: usize) -> Self {
        Self::limited(T::HELD, max)
    }

    pub const fn and(self, next: Self, name: &'static str) -> Self {
        Self::fields(&[self, next.named(name)])
    }

    pub const fn named(self, name: &'static str) -> Self {
        Self {
            open: Open::named(self.open, name),
            open_count: Open::named(self.open_count, name),
            ..self
        }
    }

    pub const fn inside(self) -> Self {
        Self {
            open: Open::inside(self.open),
            open_count: Open::inside(self.open_count),
            ..self
        }
    }

    pub const fn or(self, other: Self) -> Self {
        Self {
            bytes: higher(self.bytes, other.bytes),
            item: higher(self.item, other.item),
            memory: higher(self.memory, other.memory),
            columns: self.columns.saturating_add(other.columns),
            open: Open::first(self.open, other.open),
            open_count: Open::first(self.open_count, other.open_count),
        }
    }

    pub const fn optional(self) -> Self {
        Self::variants(&[Self::NOTHING, self])
    }

    pub const fn tagged(self, variants: usize) -> Self {
        let tag = length_of(variants.saturating_sub(1) as u64);
        Self {
            bytes: self.bytes.saturating_add(tag),
            memory: self.memory.saturating_add(8),
            columns: self.columns.saturating_add(1),
            ..self
        }
    }

    pub const fn number(bytes: usize) -> Self {
        Self {
            bytes,
            columns: 1,
            ..Self::NOTHING
        }
    }

    pub const fn text(max: usize) -> Self {
        let open = match max {
            usize::MAX => Some(Open::HERE),
            _ => None,
        };
        Self {
            open,
            ..Self::number(length_of(max as u64).saturating_add(max))
        }
    }

    pub const fn fields(fields: &[Self]) -> Self {
        let mut sum = Self::NOTHING;
        let mut index = 0;
        while index < fields.len() {
            let field = fields[index];
            sum.bytes = sum.bytes.saturating_add(field.bytes);
            sum.item = higher(sum.item, field.item);
            sum.memory = sum.memory.saturating_add(field.memory);
            sum.columns = sum.columns.saturating_add(field.columns);
            sum.open = Open::first(sum.open, field.open);
            sum.open_count = Open::first(sum.open_count, field.open_count);
            index += 1;
        }
        sum.inside()
    }

    pub const fn variants(variants: &[Self]) -> Self {
        let mut most = Self::NOTHING;
        let mut index = 0;
        while index < variants.len() {
            most = most.or(variants[index]);
            index += 1;
        }
        most.tagged(variants.len())
    }

    pub const fn array(self, count: usize) -> Self {
        let columns = self.columns.saturating_mul(count);
        Self {
            bytes: self.bytes.saturating_mul(count),
            memory: self.memory.saturating_mul(count),
            columns: if columns > ARRAY_COLUMNS {
                self.columns
            } else {
                columns
            },
            ..self.inside()
        }
    }

    pub const fn list(self, max: usize, slot: usize) -> Self {
        let count = length_of((max as u64).saturating_mul(2).saturating_add(1));
        let memory = self.memory.saturating_add(slot);
        let columns = max.div_ceil(CHUNK).saturating_mul(self.columns);
        let items = padded(self.bytes, memory).saturating_mul(max);
        Self {
            bytes: items.saturating_add(columns).saturating_add(count),
            memory: memory.saturating_mul(max),
            columns: self.columns.saturating_add(1),
            ..self.inside()
        }
    }

    pub const fn endless(self, slot: usize, rows: usize) -> Self {
        let item = padded(self.bytes, self.memory.saturating_add(slot));
        let item = item.saturating_add(self.columns.div_ceil(rows));
        let inside = self.inside();
        Self {
            bytes: length_of(u64::MAX),
            item: higher(item, self.item),
            memory: 0,
            columns: self.columns.saturating_add(1),
            open: inside.open,
            open_count: Open::first(inside.open_count, Some(Open::HERE)),
        }
    }

    pub const fn with_memory(self, memory: usize) -> Self {
        Self {
            memory: self.memory.saturating_add(memory),
            ..self
        }
    }

    pub const fn sent_list<W: Encode>(item: Self, max: usize, size: usize) -> Self {
        let slot = slot::<W>().saturating_add(size);
        match max {
            usize::MAX if W::BYTE => Self::text(usize::MAX),
            usize::MAX => item.endless(slot, W::MIN_ROWS),
            max => item.list(max, slot),
        }
    }

    pub const fn secret(self, is_secret: bool) -> Self {
        if is_secret {
            return self;
        }
        let length = match self.item {
            0 => length_of(self.bytes as u64),
            _ => length_of(u64::MAX),
        };
        Self {
            bytes: self.bytes.saturating_add(length),
            columns: 1,
            ..self
        }
    }

    pub const fn limited(held: Held, max: usize) -> Self {
        let max = lower(max, held.room);
        let mut most = match held.slot {
            None => Self::text(max),
            Some(slot) => held.item.list(max, slot),
        };
        most.bytes = most.bytes.saturating_add(held.options);
        most.columns = most.columns.saturating_add(held.options);

        if held.is_secret {
            return most.secret(false);
        }
        most
    }
}

const fn padded(bytes: usize, memory: usize) -> usize {
    higher(bytes, memory.div_ceil(MEMORY_PER_BYTE))
}

const fn higher(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

const fn lower(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

#[derive(Clone, Copy)]
pub struct Held {
    pub item: Most,
    pub slot: Option<usize>,
    pub room: usize,
    pub options: usize,
    pub is_secret: bool,
}
impl Held {
    pub const TEXT: Self = Self {
        item: Most::NOTHING,
        slot: None,
        room: usize::MAX,
        options: 0,
        is_secret: false,
    };

    pub const fn list(item: Most, slot: usize) -> Self {
        Self {
            item,
            slot: Some(slot),
            ..Self::TEXT
        }
    }
}

pub struct Within {
    max: usize,
    unit: &'static str,
    count: fn(&mut Reader<'_>) -> Result<usize, PakError>,
}
impl Within {
    pub const ALL: Self = Self {
        max: usize::MAX,
        unit: "bytes",
        count: |_| Ok(0),
    };

    pub fn of<T: MaxLen>(max: usize) -> Self {
        Self {
            max,
            unit: T::UNIT,
            count: T::count_open,
        }
    }

    pub fn plain<T: MaxLen>(max: usize) -> Self {
        Self {
            count: T::count_in,
            ..Self::of::<T>(max)
        }
    }

    pub fn check(&self, reader: &Reader<'_>) -> Result<(), PakError> {
        if self.max == usize::MAX {
            return Ok(());
        }

        let mut ahead = reader.inside(reader.rest, reader.depth);
        match (self.count)(&mut ahead) {
            Ok(count) => reader.budget.within(count, self.max, self.unit),
            // Reading it for real says what's wrong with it, and in which field.
            Err(_) => Ok(()),
        }
    }
}
