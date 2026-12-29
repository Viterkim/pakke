use super::{Encode, most::fail};

#[derive(Clone, Copy)]
pub enum Part {
    Some,
    Ok,
    Err,
    Inside,
    Item,
    Key,
    Value,
    Index(usize),
}
impl Part {
    #[inline]
    const fn passes_on(self) -> bool {
        match self {
            Self::Some | Self::Ok | Self::Err | Self::Inside => true,
            Self::Item | Self::Key | Self::Value | Self::Index(_) => false,
        }
    }

    #[inline]
    const fn number(self) -> usize {
        match self {
            Self::Some => 0,
            Self::Ok => 1,
            Self::Err => 2,
            Self::Inside => 3,
            Self::Item => 4,
            Self::Key => 5,
            Self::Value => 6,
            Self::Index(index) => index.saturating_add(7),
        }
    }

    const fn name(self) -> &'static str {
        const INDEXES: [&str; 12] = [
            "0(..)", "1(..)", "2(..)", "3(..)", "4(..)", "5(..)", "6(..)", "7(..)", "8(..)",
            "9(..)", "10(..)", "11(..)",
        ];
        match self {
            Self::Some => "some(..)",
            Self::Ok => "ok(..)",
            Self::Err => "err(..)",
            Self::Inside => "",
            Self::Item => "item(..)",
            Self::Key => "key(..)",
            Self::Value => "value(..)",
            Self::Index(index) if index < INDEXES.len() => INDEXES[index],
            Self::Index(_) => "a number that high",
        }
    }

    pub fn of_shape(name: &str) -> Option<Self> {
        Some(match name {
            "Some" => Self::Some,
            "Ok" => Self::Ok,
            "Err" => Self::Err,
            "item" => Self::Item,
            "key" => Self::Key,
            "value" => Self::Value,
            index => Self::Index(index.parse().ok()?),
        })
    }
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub max_len: usize,
    pub parts: &'static [(Part, &'static Self)],
}
impl Limits {
    pub const NONE: Self = Self {
        max_len: usize::MAX,
        parts: &[],
    };

    #[inline]
    const fn named(&self, part: Part) -> Option<&'static Self> {
        let mut index = 0;
        while index < self.parts.len() {
            let (named, limits) = self.parts[index];
            if named.number() == part.number() {
                return Some(limits);
            }
            index += 1;
        }
        None
    }

    #[inline]
    pub const fn part(&'static self, part: Part) -> Option<&'static Self> {
        match self.named(part) {
            None if part.passes_on() => Some(self),
            limits => limits,
        }
    }

    #[inline]
    pub const fn inside<T: Encode>(&'static self, part: Part) -> Option<&'static Self> {
        if const { !T::PLACE.is_limited() } {
            return None;
        }
        self.part(part)
    }

    #[inline]
    pub const fn row<T: Encode>(&'static self) -> Option<&'static Self> {
        if const { T::PLACE.is_row() && T::PLACE.is_limited() } {
            return Some(self);
        }
        self.inside::<T>(Part::Item)
    }

    #[track_caller]
    pub const fn check<T: Encode>(&self, path: &[Part]) {
        const NO_LENGTH: &str = "nothing here has a length for `max_len`. It works on text, lists, sets and maps, also in an `Option`, `Result`, `Box`, `Rc` or `Arc`. For what's in a list, map, array or tuple put it in `item(..)`, `key(..)`, `value(..)` or the number of the field, like `1(max_len = 32)`";

        match T::PLACE.find(self, path) {
            Found::Fine => (),
            Found::Own => fail(&[
                "your own type has the limits on its own fields, so this `max_len` has to go in there",
            ]),
            Found::Covered(part) => fail(&[
                "`",
                part.name(),
                "` already has a limit for what's in there, so this `max_len` wouldn't do anything",
            ]),
            Found::NoLength => fail(&[NO_LENGTH]),
            Found::NoPart(place) => place.no_such_part(path[path.len() - 1]),
        }
    }
}

#[derive(Clone, Copy)]
pub enum Holds {
    Nothing,
    Own,
    Text { room: usize },
    List { room: usize },
    Entries,
    Row,
    Fields,
    Array(usize),
    Pointer,
    Variants,
    Secret { has_own: bool },
}

#[derive(Clone, Copy)]
pub struct Place {
    pub holds: Holds,
    pub parts: &'static [(Part, &'static Self)],
}
impl Place {
    pub const NOTHING: Self = Self {
        holds: Holds::Nothing,
        parts: &[],
    };
    pub const OWN: Self = Self {
        holds: Holds::Own,
        parts: &[],
    };

    pub const fn has_length(&self) -> bool {
        match self.holds {
            Holds::Text { .. } | Holds::List { .. } | Holds::Entries => true,
            Holds::Nothing
            | Holds::Own
            | Holds::Row
            | Holds::Fields
            | Holds::Array(_)
            | Holds::Pointer
            | Holds::Variants
            | Holds::Secret { .. } => false,
        }
    }

    pub const fn is_row(&self) -> bool {
        matches!(self.holds, Holds::Row)
    }

    pub const fn is_pointer(&self) -> bool {
        matches!(self.holds, Holds::Pointer)
    }

    pub const fn opened(self) -> Self {
        match (self.holds, self.parts) {
            (Holds::Secret { .. }, [(_, inside)]) => inside.opened(),
            _ => self,
        }
    }

    pub const fn is_limited(&self) -> bool {
        if self.has_length() {
            return true;
        }

        let mut index = 0;
        while index < self.parts.len() {
            if self.parts[index].1.is_limited() {
                return true;
            }
            index += 1;
        }
        false
    }

    const fn find<'p>(&'p self, limits: &Limits, path: &[Part]) -> Found<'p> {
        let wanted = match path {
            [] if limits.max_len == usize::MAX || self.has_length() => return Found::Fine,
            [] => None,
            [wanted, ..] => Some(*wanted),
        };

        let mut found = match (self.holds, path) {
            (Holds::Own, []) => Found::Own,
            (_, []) => Found::NoLength,
            (_, [_, _, ..]) => Found::Fine,
            (_, [_]) => Found::NoPart(self),
        };
        let mut seen = false;
        let mut index = 0;
        while index < self.parts.len() {
            let (part, place) = &self.parts[index];
            let named = limits.named(*part);
            let inside = match (wanted, named) {
                (Some(wanted), Some(inside)) if wanted.number() == part.number() => {
                    let [_, path @ ..] = path else {
                        return Found::Fine;
                    };
                    Some(place.find(inside, path))
                }
                (None, Some(_)) if part.passes_on() => Some(Found::Covered(*part)),
                (_, None) if part.passes_on() => Some(place.find(limits, path)),
                _ => None,
            };
            if let Some(inside) = inside {
                if !seen || inside.rank() > found.rank() {
                    found = inside;
                }
                seen = true;
            }
            index += 1;
        }
        found
    }

    #[track_caller]
    const fn no_such_part(&self, wanted: Part) -> ! {
        let mut text = [""; 32];
        text[0] = "there's no `";
        text[1] = wanted.name();
        text[2] = "` in here to put a limit on";
        let mut length = 3;
        let mut index = 0;
        while index < self.parts.len() && length + 3 <= text.len() {
            let name = self.parts[index].0.name();
            if !name.is_empty() {
                text[length] = if length == 3 { ", it has `" } else { "`, `" };
                text[length + 1] = name;
                length += 2;
            }
            index += 1;
        }
        if length > 3 {
            text[length] = "`";
        }
        fail(&text)
    }
}

#[derive(Clone, Copy)]
enum Found<'p> {
    Fine,
    Covered(Part),
    Own,
    NoLength,
    NoPart(&'p Place),
}
impl Found<'_> {
    const fn rank(self) -> usize {
        match self {
            Self::Fine => 4,
            Self::Covered(_) => 3,
            Self::Own => 2,
            Self::NoLength => 1,
            Self::NoPart(_) => 0,
        }
    }
}

impl Default for Place {
    fn default() -> Self {
        Self::NOTHING
    }
}

pub trait Limited: Sized {
    fn limits(&mut self) -> &mut Option<&'static Limits>;

    // Clear on drop. A handwritten impl can catch a panic and go on reading the next field.
    #[cfg_attr(fast, inline(always))]
    fn limit<R>(&mut self, limits: &'static Limits, run: impl FnOnce(&mut Self) -> R) -> R {
        struct Clear<'s, S: Limited>(&'s mut S);
        impl<S: Limited> Drop for Clear<'_, S> {
            fn drop(&mut self) {
                *self.0.limits() = None;
            }
        }

        *self.limits() = Some(limits);
        run(Clear(self).0)
    }
}

/// `part!(Self, T, Part::Some, sink, sink.variant(..))`
/// Don't use `?` or `return` inside, that skips restoring the outer limits.
/// A closure here can double the time for a list of enums when rustc doesn't inline it.
macro_rules! part {
    ($whole:ty, $inside:ty, $part:expr, $flow:ident, $run:expr) => {{
        let outer = $crate::limits::step::<$whole, $inside>($crate::Limited::limits($flow), $part);
        let result = $run;
        $crate::limits::back($crate::Limited::limits($flow), outer);
        result
    }};
}
pub(crate) use part;

macro_rules! part_of_rows {
    ($row:ty, $flow:ident, $run:expr) => {{
        let outer = $crate::limits::step_in_rows::<$row>($crate::Limited::limits($flow));
        let result = $run;
        $crate::limits::back($crate::Limited::limits($flow), outer);
        result
    }};
}
pub(crate) use part_of_rows;

#[cfg_attr(fast, inline(always))]
pub fn step_in_rows<Row: Encode>(limits: &mut Option<&'static Limits>) -> Option<&'static Limits> {
    let outer = *limits;
    if let Some(whole) = outer {
        *limits = whole.row::<Row>();
    }
    outer
}

#[cfg_attr(fast, inline(always))]
pub fn step<Whole: Encode, T: Encode>(
    limits: &mut Option<&'static Limits>,
    part: Part,
) -> Option<&'static Limits> {
    if const { !Whole::PLACE.is_limited() } {
        return None;
    }

    let outer = *limits;
    if let Some(whole) = outer {
        *limits = whole.inside::<T>(part);
    }
    outer
}

#[cfg_attr(fast, inline(always))]
pub fn back(limits: &mut Option<&'static Limits>, outer: Option<&'static Limits>) {
    if outer.is_some() {
        *limits = outer;
    }
}

#[derive(Clone, Copy)]
pub struct MessageMax {
    pub bytes: usize,
    pub items: usize,
}
impl MessageMax {
    pub const NONE: Self = Self {
        bytes: usize::MAX,
        items: usize::MAX,
    };

    pub const fn of<T: Encode>() -> Self {
        Self {
            bytes: T::MAX_BYTES,
            items: T::MAX_ITEMS,
        }
    }

    pub const fn or(self, other: Self) -> Self {
        Self {
            bytes: if self.bytes > other.bytes {
                self.bytes
            } else {
                other.bytes
            },
            items: if self.items > other.items {
                self.items
            } else {
                other.items
            },
        }
    }

    pub const fn tagged(self) -> Self {
        Self {
            bytes: self.bytes.saturating_add(1),
            ..self
        }
    }
}
