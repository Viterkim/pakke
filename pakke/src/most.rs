use super::{Encode, Holds, Limits, MEMORY_PER_BYTE, Place, encode::length_of, slot};

/// Maximum encoded size in bytes. Use `max_len::<Position>()` as a const for your buffer size.
///
/// When a field lacks a limit, pakke names the field in the compile error. For a handwritten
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
        (usize::MAX, ..) => panic!("the combined size limits reach or exceed usize::MAX"),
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
                "this type has no size limit. Wrap the value in a struct and put `#[pak(max_len = ..)]` on the struct"
            );
        };
        if self.can_limit_field {
            fail(&[
                field,
                " has no length limit. Put `#[pak(max_len = ..)]` on the field or the message type",
            ]);
        }
        fail(&[
            "unbounded data in ",
            field,
            ". Put `#[pak(",
            limit,
            " = ..)]` on the message type",
        ])
    }
}

#[track_caller]
pub const fn fail(parts: &[&str]) -> ! {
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
    pub open: Option<Open>,
    pub open_count: Option<Open>,
}
impl Most {
    pub const NOTHING: Self = Self {
        bytes: 0,
        item: 0,
        memory: 0,
        open: None,
        open_count: None,
    };
    pub const UNLIMITED: Self = Self::text(usize::MAX).inside();

    // A direct reference to `T::MOST` can cause a const cycle even without a call to `max_len`.
    pub const fn of<T: Encode>() -> Self {
        T::MOST
    }

    pub const fn within<T: Encode>(limits: &'static Limits) -> Self {
        Self::inside_place(&T::PLACE, &T::HELD, Some(limits))
    }

    pub const fn container(place: &Place, held: &Held) -> Self {
        Self::inside_place(place, held, None)
    }

    const fn inside_place(place: &Place, held: &Held, limits: Option<&'static Limits>) -> Self {
        let max = match limits {
            Some(limits) => limits.max_len,
            None => usize::MAX,
        };
        match place.holds {
            Holds::Nothing | Holds::Own => held.own,
            Holds::Text { room } => Self::text(min_size(max, room)),
            Holds::List { room } => Self::part(place, held, limits, 0).listed(
                min_size(max, room),
                held.slot,
                held.is_bytes,
            ),
            Holds::Entries => {
                let row = match place.parts.len() {
                    1 => Self::part(place, held, limits, 0),
                    _ => Self::all_parts(place, held, limits),
                };
                row.listed(max, held.slot, held.is_bytes)
                    .with_memory(held.first)
                    .inside()
            }
            Holds::Row | Holds::Fields => Self::all_parts(place, held, limits),
            Holds::Array(count) => Self::part(place, held, limits, 0).array(count),
            Holds::Pointer => Self::part(place, held, limits, 0).with_memory(held.slot),
            Holds::Variants => {
                let mut largest = Self::NOTHING;
                let mut index = 0;
                while index < place.parts.len() {
                    largest = largest.or(Self::part(place, held, limits, index));
                    index += 1;
                }
                largest.tagged(2)
            }
            Holds::Secret { has_own } => Self::part(place, held, limits, 0).secret(has_own),
        }
    }

    const fn part(
        place: &Place,
        held: &Held,
        limits: Option<&'static Limits>,
        index: usize,
    ) -> Self {
        let (part, inside) = place.parts[index];
        let limits = match limits {
            Some(limits) => limits.part(part),
            None => None,
        };
        Self::inside_place(inside, held.parts[index], limits)
    }

    const fn all_parts(place: &Place, held: &Held, limits: Option<&'static Limits>) -> Self {
        let mut sum = Self::NOTHING;
        let mut index = 0;
        while index < place.parts.len() {
            sum = sum.plus(Self::part(place, held, limits, index));
            index += 1;
        }
        sum.inside()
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
            open: Open::first(self.open, other.open),
            open_count: Open::first(self.open_count, other.open_count),
        }
    }

    pub const fn optional(self) -> Self {
        self.tagged(2)
    }

    pub const fn tagged(self, variants: usize) -> Self {
        let tag = length_of(variants.saturating_sub(1) as u64);
        Self {
            bytes: self.bytes.saturating_add(tag),
            memory: self.memory.saturating_add(8),
            ..self
        }
    }

    pub const fn number(bytes: usize) -> Self {
        Self {
            bytes,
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
            sum = sum.plus(fields[index]);
            index += 1;
        }
        sum.inside()
    }

    const fn plus(self, field: Self) -> Self {
        Self {
            bytes: self.bytes.saturating_add(field.bytes),
            item: max_size(self.item, field.item),
            memory: self.memory.saturating_add(field.memory),
            open: Open::first(self.open, field.open),
            open_count: Open::first(self.open_count, field.open_count),
        }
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
        Self {
            bytes: self.bytes.saturating_mul(count),
            memory: self.memory.saturating_mul(count),
            ..self.inside()
        }
    }

    pub const fn list(self, max: usize, slot: usize) -> Self {
        let count = length_of((max as u64).saturating_mul(2).saturating_add(1));
        let memory = self.memory.saturating_add(slot);
        let items = padded(self.bytes, memory).saturating_mul(max);
        Self {
            bytes: items.saturating_add(count),
            memory: memory.saturating_mul(max),
            ..self.inside()
        }
    }

    pub const fn endless(self, slot: usize) -> Self {
        let item = padded(self.bytes, self.memory.saturating_add(slot));
        let inside = self.inside();
        Self {
            bytes: length_of(u64::MAX),
            item: max_size(item, self.item),
            memory: 0,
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
        item.listed(max, slot::<W>().saturating_add(size), W::BYTE)
    }

    const fn listed(self, max: usize, slot: usize, is_bytes: bool) -> Self {
        match max {
            usize::MAX if is_bytes => Self::text(usize::MAX),
            usize::MAX => self.endless(slot),
            max => self.list(max, slot),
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
            ..self
        }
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
    own: Most,
    is_bytes: bool,
    slot: usize,
    first: usize,
    parts: &'static [&'static Self],
}
impl Held {
    pub const fn own(own: Most) -> Self {
        Self {
            own,
            is_bytes: false,
            slot: 0,
            first: 0,
            parts: &[],
        }
    }

    pub const fn parts(parts: &'static [&'static Self]) -> Self {
        Self {
            parts,
            ..Self::own(Most::NOTHING)
        }
    }

    pub const fn list<T: Encode>(slot: usize, parts: &'static [&'static Self]) -> Self {
        Self {
            is_bytes: T::BYTE,
            slot,
            ..Self::parts(parts)
        }
    }

    pub const fn map<Row: Encode>(
        slot: usize,
        first: usize,
        parts: &'static [&'static Self],
    ) -> Self {
        Self {
            first,
            ..Self::list::<Row>(slot, parts)
        }
    }

    pub const fn pointer(slot: usize, inside: &'static [&'static Self]) -> Self {
        Self {
            slot,
            ..Self::parts(inside)
        }
    }
}
