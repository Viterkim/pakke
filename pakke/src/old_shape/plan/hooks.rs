use super::{Form, Node};
use crate::{
    Defaults, Kind, Pak, PakError, PakField, Parts, Reader, Slots, Walk,
    table::{Columns, Group},
};
#[cfg(feature = "std")]
use crate::{Encode, Shape, Writer, explain::reason};
#[cfg(feature = "std")]
use alloc::format;
use alloc::{
    collections::BTreeMap,
    string::String,
    vec,
    vec::{IntoIter, Vec},
};
#[cfg(feature = "std")]
use core::fmt::{Arguments, Display};
use core::mem;
#[cfg(feature = "std")]
use std::panic::{AssertUnwindSafe, catch_unwind};

pub type TryField = fn((usize, usize), &mut Reader<'_>) -> Result<(), PakError>;

#[cfg_attr(not(feature = "std"), allow(dead_code))]
pub enum DefaultCheck {
    Valid,
    Refused(String),
    Panicked,
}

type Was = &'static [(usize, usize, &'static str)];

#[derive(Clone, Copy)]
pub struct Hook {
    pub defaulted: &'static [(usize, usize)],
    pub resets: &'static [(usize, usize)],
    pub check_default: fn(&Self, (usize, usize)) -> DefaultCheck,
    pub defaults: fn(&mut Defaults<'_>) -> Result<(), PakError>,
    columns: Columns,
    was: Was,
    pub try_field: TryField,
    pub skips: bool,
}
impl Hook {
    fn of<T: Pak>() -> Self {
        Self {
            defaulted: T::DEFAULTS,
            resets: T::RESETS,
            check_default: |_, _| DefaultCheck::Valid,
            defaults: T::defaults,
            columns: T::columns,
            was: T::WAS,
            try_field: |at, reader| T::try_field(at, reader).map_err(|failed| reader.why(failed)),
            skips: T::SKIPS,
        }
    }

    #[cfg(feature = "std")]
    fn sent<T: Encode>() -> Self {
        Self {
            defaulted: T::DEFAULTS,
            resets: T::RESETS,
            check_default: Self::try_default,
            defaults: T::own_defaults,
            columns: T::columns,
            was: T::WAS,
            try_field: |_, _| Ok(()),
            skips: T::SKIPS,
        }
    }

    #[cfg(feature = "std")]
    fn try_default(&self, (variant, field): (usize, usize)) -> DefaultCheck {
        let mut writer = Writer {
            plain: true,
            ..Writer::inside(0)
        };
        let mut defaults = Defaults {
            writer: &mut writer,
            variant,
            fields: &mut [(field, 0..0)],
            failed: None,
        };
        // A default can depend on initialization in `main`, which tests skip.
        let result = catch_unwind(AssertUnwindSafe(|| (self.defaults)(&mut defaults)));
        match result {
            Ok(Ok(())) => DefaultCheck::Valid,
            Ok(Err(error)) => DefaultCheck::Refused(match error.field() {
                Some(field) => format!("{field}, {}", reason(&error)),
                None => reason(&error),
            }),
            Err(_) => DefaultCheck::Panicked,
        }
    }

    pub fn name(&self, variant: usize, field: usize) -> Option<PakField> {
        let mut name = Name {
            variant,
            field,
            found: None,
        };
        (self.columns)(&mut name);
        name.found
    }

    pub fn row(&self) -> usize {
        let mut row = Row(0);
        (self.columns)(&mut row);
        row.0
    }

    pub fn all<T: Pak>(nodes: &mut Vec<Node<'_>>) -> Types {
        let mut hooks = Hooks::new(nodes);
        hooks.part::<T>();
        hooks.types
    }

    #[cfg(feature = "std")]
    pub fn all_sent<T: Encode>(nodes: &mut Vec<Node<'_>>) -> Option<Types> {
        let mut hooks = Hooks::new(nodes);
        hooks.item::<T>("");
        (!hooks.sent_only).then_some(hooks.types)
    }

    fn id(&self) -> Id {
        let address = |function: *const ()| function as usize;
        let functions = [
            address(self.defaults as *const ()),
            address(self.columns as *const ()),
            address(self.try_field as *const ()),
        ];
        (self.defaulted, self.resets, self.was, functions)
    }
}

type Id = (
    &'static [(usize, usize)],
    &'static [(usize, usize)],
    Was,
    [usize; 3],
);

struct Name {
    variant: usize,
    field: usize,
    found: Option<PakField>,
}
impl Walk for Name {
    fn fields(&mut self, ty: &'static str, fields: &[(&'static str, Columns)]) {
        let field = fields.get(self.field);
        self.found = field.map(|&(name, _)| PakField { ty, name });
    }

    fn variants(&mut self, _: usize, groups: &[(usize, Slots, Columns)]) {
        let mut groups = groups.iter();
        if let Some(&(_, _, columns)) = groups.find(|&&(tag, _, _)| tag == self.variant) {
            columns(self);
        }
    }

    fn number(&mut self, _: Kind) {}

    fn text(&mut self) {}

    fn stream(&mut self) {}

    fn list(&mut self, _: Group) {}

    fn repeat(&mut self, _: usize, _: Group) {}
}

struct Row(usize);
impl Walk for Row {
    fn fields(&mut self, _: &'static str, _: &[(&'static str, Columns)]) {}

    fn variants(&mut self, _: usize, _: &[(usize, Slots, Columns)]) {}

    fn number(&mut self, _: Kind) {}

    fn text(&mut self) {}

    fn stream(&mut self) {}

    fn list(&mut self, items: Group) {
        self.0 = items.item;
    }

    fn repeat(&mut self, _: usize, items: Group) {
        self.0 = items.item;
    }
}

pub struct Types {
    pub hooks: Vec<Option<Hook>>,
    was: Vec<Option<Was>>,
}
impl Types {
    pub fn skips(&self) -> bool {
        self.hooks.iter().flatten().any(|hook| hook.skips)
    }

    pub fn has_resets(&self) -> bool {
        self.hooks
            .iter()
            .flatten()
            .any(|hook| !hook.resets.is_empty())
    }

    pub fn has_type_alias(&self, node: usize, name: &str) -> bool {
        let (tag, field) = Defaults::WHOLE;
        self.was(node, tag, field).any(|was| was == name)
    }

    pub fn has_member_alias(&self, node: usize, name: &str) -> bool {
        let was = self.was[node].unwrap_or_default();
        was.iter()
            .any(|was| (was.0, was.1) != Defaults::WHOLE && was.2 == name)
    }

    pub fn was(&self, node: usize, tag: usize, field: usize) -> impl Iterator<Item = &'static str> {
        let was = self.was[node].unwrap_or_default().iter();
        was.filter(move |was| (was.0, was.1) == (tag, field))
            .map(|was| was.2)
    }
}

type PartIndex = (usize, usize, usize);

struct Hooks<'h, 't> {
    nodes: &'h mut Vec<Node<'t>>,
    types: Types,
    ids: Vec<Option<Id>>,
    others: BTreeMap<(usize, Id), usize>,
    parts: IntoIter<Option<PartIndex>>,
    in_secret: bool,
    #[cfg(feature = "std")]
    sent_only: bool,
}
impl<'h, 't> Hooks<'h, 't> {
    fn new(nodes: &'h mut Vec<Node<'t>>) -> Self {
        let count = nodes.len();
        Self {
            nodes,
            types: Types {
                hooks: vec![None; count],
                was: vec![None; count],
            },
            ids: vec![None; count],
            others: BTreeMap::new(),
            parts: vec![None].into_iter(),
            in_secret: false,
            #[cfg(feature = "std")]
            sent_only: false,
        }
    }

    fn claim(&mut self, part_index: Option<PartIndex>, id: &Id) -> usize {
        let index = match part_index {
            Some((node, tag, part)) => self.nodes[node].variants[tag].parts[part].node,
            None => 0,
        };
        let Some(known) = &self.ids[index] else {
            self.ids[index] = Some(*id);
            return index;
        };
        if known == id {
            return index;
        }
        let Some((node, tag, part)) = part_index else {
            return index;
        };

        let other = match self.others.get(&(index, *id)) {
            Some(&other) => other,
            None => {
                let other = self.nodes.len();
                self.nodes.push(self.nodes[index].clone());
                self.types.hooks.push(None);
                self.types.was.push(None);
                self.ids.push(Some(*id));
                self.others.insert((index, *id), other);
                other
            }
        };
        self.nodes[node].variants[tag].parts[part].node = other;
        other
    }

    fn next(&mut self, hook: Hook, is_secret: bool, inside: fn(&mut Self)) {
        let Some(part_index) = self.parts.next() else {
            return;
        };
        let id = hook.id();
        let mut index = self.claim(part_index, &id);
        let known = match self.in_secret {
            true => self.types.was[index].is_some(),
            false => self.types.hooks[index].is_some(),
        };
        if known {
            return;
        }

        let was_in_secret = self.in_secret;
        if !was_in_secret {
            self.types.hooks[index] = Some(hook);
        }
        if self.nodes[index].form == Form::Secret {
            self.in_secret = true;
            // A type marked `#[pak(secret)]` represents both the wrapper and its contents.
            if is_secret {
                index = self.claim(Some((index, 0, 0)), &id);
            }
        }
        self.types.was[index] = Some(hook.was);

        let variants = self.nodes[index].variants.iter().enumerate();
        let parts = variants.flat_map(|(tag, variant)| {
            let parts = 0..variant.parts.len();
            parts.map(move |part| Some((index, tag, part)))
        });
        let parts: Vec<_> = parts.collect();
        let outer = mem::replace(&mut self.parts, parts.into_iter());
        inside(self);

        self.parts = outer;
        self.in_secret = was_in_secret;
    }
}
impl Parts for Hooks<'_, '_> {
    fn part<T: Pak>(&mut self) {
        self.next(Hook::of::<T>(), T::SECRET, T::parts);
    }
}
#[cfg(feature = "std")]
impl Shape for Hooks<'_, '_> {
    fn opaque<T: Encode>(&mut self) {}

    fn leaf(&mut self, _: Arguments<'_>) {}

    fn container(&mut self, _: Arguments<'_>) {}

    fn secret<T: Encode>(&mut self) {
        self.item::<T>("");
    }

    fn item<T: Encode>(&mut self, _: &str) {
        self.sent_only |= T::SENT_ONLY;
        match T::SECRET {
            true => self.next(Hook::sent::<T>(), true, T::open_shape),
            false => self.next(Hook::sent::<T>(), false, T::wire_shape),
        }
    }

    fn record(&mut self, _: &str, _: &str, _: &[&dyn Display]) {}

    fn variant(&mut self, _: &str) {}

    fn end_variant(&mut self) {}

    fn field<T: Encode>(&mut self, name: &str, _: Option<usize>) {
        self.item::<T>(name);
    }
}
