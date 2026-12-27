use super::{
    Encode, MEMORY_PER_BYTE, MaxLen,
    encode::length_of,
    slot,
    table::{ARRAY_COLUMNS, CHUNK},
};

/// Maximum encoded size in bytes. Use `max_len::<Position>()` as a const for your buffer size.
///
/// If pakke can't work it out, the compile error names the field missing a limit. For a handwritten
/// impl or recursive type, put `#[pak(max_len = ..)]` on the message type. With mutually recursive
/// types rustc reports `cycle detected` even with a limit.
pub const fn max_len<T: Encode>() -> usize {
    const { max_encoded_len::<T>() }
}

#[track_caller]
const fn max_encoded_len<T: Encode>() -> usize {
    let limits = T::MOST;
    let items = match (limits.item, T::MAX_ITEMS) {
        (0, _) => 0,
        (_, usize::MAX) => usize::MAX,
        (item, items) => item.saturating_mul(items),
    };

    let bytes = padded(limits.bytes, limits.memory).saturating_add(items);
    let max = min_size(bytes, T::MAX_BYTES);
    match (max, limits.open, limits.open_count) {
        (usize::MAX, Some(open), _) => open.fail("max_len"),
        (usize::MAX, None, Some(open)) if T::MAX_ITEMS == usize::MAX => open.fail("max_items"),
        (usize::MAX, ..) => panic!("all the limits in this type together are more than a usize"),
        (bytes, ..) => bytes,
    }
}

#[derive(Clone, Copy)]
pub struct Open {
    field: Option<&'static str>,
    can_limit_field: bool,
}
impl Open {
    const HERE: Self = Self {
        field: None,
        can_limit_field: true,
    };

    const fn inside(open: Option<Self>) -> Option<Self> {
        match open {
            Some(Self { field: None, .. }) => Some(Self {
                field: None,
                can_limit_field: false,
            }),
            open => open,
        }
    }

    const fn named(open: Option<Self>, name: &'static str) -> Option<Self> {
        match open {
            Some(Self {
                field: None,
                can_limit_field,
            }) => Some(Self {
                field: Some(name),
                can_limit_field,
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
        if self.can_limit_field {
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
    // One header byte per column, even if the whole column is zeros.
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

    // Referring to `T::MOST` directly can cause a cycle even when nobody calls `max_len`.
    pub const fn of<T: Encode>() -> Self {
        T::MOST
    }

    pub const fn within<T: MaxLen>(max: usize) -> Self {
        Self::limited(T::HELD, max)
    }

    pub const fn and(self, next: Self, name: &'static str) -> Self {
        Self::fields([self, next.named(name)])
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
            bytes: max_size(self.bytes, other.bytes),
            item: max_size(self.item, other.item),
            memory: max_size(self.memory, other.memory),
            columns: self.columns.saturating_add(other.columns),
            open: Open::first(self.open, other.open),
            open_count: Open::first(self.open_count, other.open_count),
        }
    }

    pub const fn optional(self) -> Self {
        Self::variants([Self::NOTHING, self])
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

    pub const fn fields<const N: usize>(fields: [Self; N]) -> Self {
        let mut sum = Self::NOTHING;
        let mut index = 0;
        while index < N {
            let field = fields[index];
            sum.bytes = sum.bytes.saturating_add(field.bytes);
            sum.item = max_size(sum.item, field.item);
            sum.memory = sum.memory.saturating_add(field.memory);
            sum.columns = sum.columns.saturating_add(field.columns);
            sum.open = Open::first(sum.open, field.open);
            sum.open_count = Open::first(sum.open_count, field.open_count);
            index += 1;
        }
        sum.inside()
    }

    pub const fn variants<const N: usize>(variants: [Self; N]) -> Self {
        let mut limits = Self::NOTHING;
        let mut index = 0;
        while index < N {
            limits = limits.or(variants[index]);
            index += 1;
        }
        limits.tagged(N)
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
            item: max_size(item, self.item),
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
        let max = min_size(max, held.room);
        let mut limits = match held.slot {
            None => Self::text(max),
            Some(slot) => held.item.list(max, slot),
        };
        limits.bytes = limits.bytes.saturating_add(held.options);
        limits.columns = limits.columns.saturating_add(held.options);

        let mut secret = 0;
        while secret < held.secrets {
            limits = limits.secret(false);
            secret += 1;
        }
        limits
    }
}

const fn padded(bytes: usize, memory: usize) -> usize {
    max_size(bytes, memory.div_ceil(MEMORY_PER_BYTE))
}

const fn max_size(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}

const fn min_size(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

#[derive(Clone, Copy)]
pub struct Held {
    pub item: Most,
    pub slot: Option<usize>,
    pub room: usize,
    pub options: usize,
    pub secrets: usize,
}
impl Held {
    pub const TEXT: Self = Self {
        item: Most::NOTHING,
        slot: None,
        room: usize::MAX,
        options: 0,
        secrets: 0,
    };

    pub const fn list(item: Most, slot: usize) -> Self {
        Self {
            item,
            slot: Some(slot),
            ..Self::TEXT
        }
    }
}
