use super::Planner;
use crate::{
    Defaults, PakError,
    old_shape::shape::{Form, MOVED, Node, Part, Variant},
};
use alloc::{
    borrow::ToOwned,
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};

const NAME_MEMORY: usize = 64;

impl Planner<'_> {
    // Only the name distinguishes a nested `Kmh(f32)` from `Mph(f32)`.
    pub fn is_same_struct(
        &self,
        pair: (usize, usize),
        is_root: bool,
        places: &[Option<usize>],
    ) -> bool {
        let (old, new) = (&self.old[pair.0], &self.new[pair.1]);
        if old.label == new.label || new.can_name_tuple(old) {
            return true;
        }

        let matched = |(part, place): (&Part<'_>, &Option<usize>)| {
            place.is_some_and(|place| {
                is_root || !part.is_positional() || !new.parts()[place].is_positional()
            })
        };
        let is_empty = old.parts().is_empty() && new.parts().is_empty();
        self.can_rename(pair)
            && (old.name() == new.name()
                || self.has_type_alias(pair)
                || is_root && is_empty
                || old.parts().iter().zip(places).any(matched))
    }

    // `Range` and `RangeInclusive` have identical fields.
    pub fn can_rename(&self, pair: (usize, usize)) -> bool {
        let (old, new) = (&self.old[pair.0], &self.new[pair.1]);
        let is_same = old.type_args() == new.type_args()
            || old.type_args().is_empty() && self.has_type_alias(pair);
        old.is_derived() && new.is_derived() && is_same
    }

    fn has_type_alias(&self, (old, new): (usize, usize)) -> bool {
        self.types.has_type_alias(new, self.old[old].name())
    }

    pub fn places(
        &self,
        now: Option<usize>,
        old: &Variant<'_>,
        new: &Variant<'_>,
        tag: usize,
    ) -> Result<Vec<Option<usize>>, PakError> {
        let [old, new] = [old, new].map(|variant| variant.parts.iter().map(|part| part.name));
        self.match_names(old.collect(), new.collect(), |index| {
            now.map(|now| self.types.was(now, tag, index))
        })
    }

    pub fn variant_places(
        &self,
        now: Option<usize>,
        old: &Node<'_>,
        new: &Node<'_>,
    ) -> Result<Vec<Option<usize>>, PakError> {
        let [old, new] = [old, new].map(|node| node.variants.iter().map(|variant| variant.name));
        self.match_names(old.collect(), new.collect(), |tag| {
            now.map(|now| self.types.was(now, tag, Defaults::VARIANT))
        })
    }

    // `was = "a"` wins over a new field named `a`.
    fn match_names<I: Iterator<Item = &'static str>>(
        &self,
        old: Vec<&str>,
        new: Vec<&str>,
        was: impl Fn(usize) -> Option<I>,
    ) -> Result<Vec<Option<usize>>, PakError> {
        self.budget
            .charge((old.len() + new.len()).saturating_mul(NAME_MEMORY))?;
        if old == new {
            return Ok((0..old.len()).map(Some).collect());
        }

        let [old_indices, new_indices] = [&old, &new].map(|names| {
            let names = names.iter().enumerate().rev();
            names
                .map(|(index, &name)| (name, index))
                .collect::<BTreeMap<_, _>>()
        });
        let mut places: Vec<_> = old
            .iter()
            .enumerate()
            .map(|(index, name)| {
                if new.get(index) == Some(name) {
                    Some(index)
                } else {
                    new_indices.get(name).copied()
                }
            })
            .collect();

        let mut pending = unmatched(&places, new.len());
        while let Some(index) = pending.pop() {
            let mut names = was(index).into_iter().flatten();
            let from = names.find_map(|name| old_indices.get(name).copied());
            if let Some(from) = from {
                pending.extend(places[from].replace(index));
            }
        }
        Ok(places)
    }
}

pub fn unmatched(places: &[Option<usize>], count: usize) -> Vec<usize> {
    let mut is_new = vec![true; count];
    for &place in places.iter().flatten() {
        is_new[place] = false;
    }

    (0..count).filter(|&index| is_new[index]).collect()
}

pub fn in_order(places: &[Option<usize>]) -> bool {
    places
        .iter()
        .enumerate()
        .all(|(index, place)| *place == Some(index))
}

pub enum Mixed {
    Fields(&'static str),
    Names(String),
}

pub fn mixed_up(old: &[Part<'_>], new: &[Part<'_>], places: &[Option<usize>]) -> Option<Mixed> {
    let positional = |parts: &[Part<'_>]| parts.iter().all(Part::is_positional);
    if old.is_empty() || new.is_empty() && !positional(old) {
        return None;
    }
    // The search below is quadratic for large tuples.
    if old.len() == new.len() && in_order(places) {
        return None;
    }

    let renamed = |(old, place): (&Part<'_>, &Option<usize>)| {
        place.is_some_and(|place| old.is_positional() != new[place].is_positional())
    };
    if old.iter().zip(places).any(renamed) {
        return None;
    }

    match (positional(old), positional(new)) {
        (true, _) if new.is_empty() => Some(Mixed::Fields(
            "has fields in what's saved and none in your type",
        )),
        (true, true) => {
            let place = |part: &Part<'_>| part.name.parse::<usize>().unwrap_or(usize::MAX);
            let end = |parts: &[Part<'_>]| parts.iter().map(place).max();
            let is_in = |parts: &[Part<'_>], part: &Part<'_>| {
                parts.iter().any(|other| other.name == part.name)
            };
            let added: Vec<_> = new.iter().filter(|new| !is_in(old, new)).collect();
            let removed = old.iter().any(|old| !is_in(new, old));
            let last = end(old);
            if last > end(new) || removed && !added.is_empty() {
                let reason = "has a field in what's saved that isn't in your type, and without names it could be any of them";
                return Some(Mixed::Fields(reason));
            }

            let inserted = added.into_iter().any(|new| Some(place(new)) < last);
            inserted.then_some(Mixed::Fields(
                "has a field in your type that isn't in what's saved and isn't at the end, and without names it could be any of them",
            ))
        }
        (true, false) => Some(Mixed::Names(format!(
            "has no names for its fields in what's saved, and your type has them. Say which one it was with `#[pak(was = \"{}\")]`, that's the first",
            old[0].name
        ))),
        (false, true) => Some(Mixed::Names(format!(
            "has names for its fields in what's saved, and your type has none. Say which one it was with `#[pak(was = \"{}\")]`",
            old[0].name
        ))),
        (false, false) => None,
    }
}

pub struct Names<'p> {
    old: [BTreeMap<String, BTreeSet<&'p str>>; 2],
    new: [BTreeMap<String, BTreeSet<&'p str>>; 2],
}
impl<'p> Names<'p> {
    pub fn new(old: &'p [Node<'p>], new: &'p [Node<'p>]) -> Self {
        let [old, new] = [old, new].map(|nodes| {
            let mut names = MOVED.map(|_| BTreeMap::<_, BTreeSet<_>>::new());
            for node in nodes.iter().filter(|node| node.form == Form::Handwritten) {
                for (short, names) in MOVED.iter().zip(&mut names) {
                    names
                        .entry(short(node.label))
                        .or_default()
                        .insert(node.label);
                }
            }
            names
        });
        Self { old, new }
    }

    // Accept a module move only when the old name was unique and the old path is gone.
    pub fn is_same(&self, old: &str, new: &str) -> bool {
        let moved = |(index, short): (usize, &fn(&str) -> String)| {
            let key = short(old);
            let was = self.old[index].get(&key).map_or(0, BTreeSet::len);
            let now = self.new[index].get(&key);
            key == short(new) && was == 1 && now.is_some_and(|now| !now.contains(old))
        };
        old == new || MOVED.iter().enumerate().any(moved)
    }
}

pub fn renamed<'n>(
    reason: &str,
    mut names: impl Iterator<Item = &'n str>,
    places: &[Option<usize>],
) -> String {
    let missing = places.iter().position(Option::is_none);
    match missing.and_then(|index| names.nth(index)) {
        Some(name) => format!(
            "{reason}. In there {name} isn't in your type. If it only has another name, put `#[pak(was = \"{name}\")]` on it"
        ),
        None => reason.to_owned(),
    }
}

pub fn type_rename_hint(old: &Node<'_>, new: &Node<'_>) -> String {
    let both_derived = old.is_derived() && new.is_derived() && old.form == new.form;
    if both_derived && (old.type_args() == new.type_args() || old.type_args().is_empty()) {
        return match shares_names(old, new) {
            true => format!(
                ". If that's only a new name, put `#[pak(was = \"{}\")]` on {}",
                old.name(),
                new.name()
            ),
            false => String::new(),
        };
    }

    // There's nowhere to put `was` on `Channel` in `Id<Channel>` or on a handwritten type.
    let can_replace = match (old.form, new.form) {
        (Form::Handwritten, Form::Handwritten) => {
            old.label.rsplit(' ').next() == new.label.rsplit(' ').next()
        }
        _ => {
            let can_have_args = |node: &Node<'_>| node.is_derived() || node.name() == "PhantomData";
            can_have_args(old)
                && can_have_args(new)
                && old.form == new.form
                && old.type_args() != new.type_args()
        }
    };
    if !can_replace {
        return String::new();
    }

    // Keep the `struct ` prefix so replacing `Id<Channel>` won't change `MyId<Channel>`.
    let label = |node: &Node<'_>| match node.label.split_once(" VERSION = ") {
        Some((name, _)) => format!("{name} VERSION"),
        None => node.label.to_owned(),
    };
    format!(
        ". If that's only a new name, put it in the shape with `shape.replace(\"{}\", \"{}\")`",
        label(old),
        label(new)
    )
}

fn shares_names(old: &Node<'_>, new: &Node<'_>) -> bool {
    let old: BTreeSet<_> = old.names().into_iter().collect();
    let new = new.names();
    old.is_empty() && new.is_empty() || new.iter().any(|name| old.contains(name))
}
