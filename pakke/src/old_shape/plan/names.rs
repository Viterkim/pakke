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
    /// Without field names a `Kmh(f32)` and a `Mph(f32)` only differ in what they're called, so then the name
    /// has to be the same. The outermost one can have any name.
    pub fn is_same_struct(
        &self,
        pair: (usize, usize),
        is_outermost: bool,
        places: &[Option<usize>],
    ) -> bool {
        let (old, new) = (&self.old[pair.0], &self.new[pair.1]);
        if old.label == new.label {
            return true;
        }

        let is_there = |(part, place): (&Part<'_>, &Option<usize>)| {
            place.is_some_and(|place| {
                is_outermost || !part.is_place() || !new.parts()[place].is_place()
            })
        };
        let is_empty = old.parts().is_empty() && new.parts().is_empty();
        self.can_be(pair)
            && (old.name() == new.name()
                || self.was_called(pair)
                || is_outermost && is_empty
                || old.parts().iter().zip(places).any(is_there))
    }

    /// A `Range` has the same fields as a `RangeInclusive`, so the ones from std can't have a new name.
    pub fn can_be(&self, pair: (usize, usize)) -> bool {
        let (old, new) = (&self.old[pair.0], &self.new[pair.1]);
        let is_same = old.of() == new.of() || old.of().is_empty() && self.was_called(pair);
        old.is_yours() && new.is_yours() && is_same
    }

    fn was_called(&self, (old, new): (usize, usize)) -> bool {
        self.types.was_called(new, self.old[old].name())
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

    /// When `a` is called `b` now and there's a new `a`, the old `a` goes to `b`. Today's `a` then looks for
    /// its own `was`.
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

        let [befores, afters] = [&old, &new].map(|names| {
            let names = names.iter().enumerate().rev();
            names
                .map(|(index, &name)| (name, index))
                .collect::<BTreeMap<_, _>>()
        });
        // Two parts without a name are only the same one when they're in the same place.
        let place = |(index, name): (usize, &&str)| match new.get(index) == Some(name) {
            true => Some(index),
            false => afters.get(name).copied(),
        };
        let mut places: Vec<_> = old.iter().enumerate().map(place).collect();
        let mut left = without(&places, new.len());
        while let Some(index) = left.pop() {
            let mut names = was(index).into_iter().flatten();
            let from = names.find_map(|name| befores.get(name).copied());
            if let Some(from) = from {
                left.extend(places[from].replace(index));
            }
        }
        Ok(places)
    }
}

pub fn without(places: &[Option<usize>], count: usize) -> Vec<usize> {
    let mut is_new = vec![true; count];
    places
        .iter()
        .flatten()
        .for_each(|&place| is_new[place] = false);
    (0..count).filter(|&index| is_new[index]).collect()
}

pub fn in_order(places: &[Option<usize>]) -> bool {
    let mut places = places.iter().enumerate();
    places.all(|(index, place)| *place == Some(index))
}

pub enum Mixed {
    Fields(&'static str),
    Names(String),
}

/// Without names only the place says which field is which. With one gone or one new in the middle, every
/// field after it could be another one.
pub fn mixed_up(old: &[Part<'_>], new: &[Part<'_>], places: &[Option<usize>]) -> Option<Mixed> {
    let has_places = |parts: &[Part<'_>]| parts.iter().all(Part::is_place);
    if old.is_empty() || new.is_empty() && !has_places(old) {
        return None;
    }
    // The shape can come from a stranger with a million fields, and below every one looks at all the others.
    if old.len() == new.len() && in_order(places) {
        return None;
    }

    let has_name = |(old, place): (&Part<'_>, &Option<usize>)| {
        place.is_some_and(|place| old.is_place() != new[place].is_place())
    };
    if old.iter().zip(places).any(has_name) {
        return None;
    }

    match (has_places(old), has_places(new)) {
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
            let is_gone = old.iter().any(|old| !is_in(new, old));
            let last = end(old);
            if last > end(new) || is_gone && !added.is_empty() {
                let why = "has a field in what's saved that isn't in your type, and without names it could be any of them";
                return Some(Mixed::Fields(why));
            }

            let is_mixed = added.into_iter().any(|new| Some(place(new)) < last);
            is_mixed.then_some(Mixed::Fields(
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

    /// One that moved to another module only counts when nothing else had that name, or another type could
    /// have taken its place.
    pub fn is_same(&self, old: &str, new: &str) -> bool {
        let moved = |(way, short): (usize, &fn(&str) -> String)| {
            let key = short(old);
            let was = self.old[way].get(&key).map_or(0, BTreeSet::len);
            let now = self.new[way].get(&key);
            key == short(new) && was == 1 && now.is_some_and(|now| !now.contains(old))
        };
        old == new || MOVED.iter().enumerate().any(moved)
    }
}

pub fn renamed<'n>(
    why: &str,
    mut names: impl Iterator<Item = &'n str>,
    places: &[Option<usize>],
) -> String {
    let gone = places.iter().position(Option::is_none);
    match gone.and_then(|gone| names.nth(gone)) {
        Some(name) => format!(
            "{why}. In there {name} isn't in your type. If it only has another name, put `#[pak(was = \"{name}\")]` on it"
        ),
        None => why.to_owned(),
    }
}

pub fn new_name(old: &Node<'_>, new: &Node<'_>) -> String {
    let are_yours = old.is_yours() && new.is_yours() && old.form == new.form;
    if are_yours && (old.of() == new.of() || old.of().is_empty()) {
        return match is_alike(old, new) {
            true => format!(
                ". If that's only a new name, put `#[pak(was = \"{}\")]` on {}",
                old.name(),
                new.name()
            ),
            false => String::new(),
        };
    }

    // There's no place for a `was` on the `Channel` in an `Id<Channel>` or on a handwritten type, so the
    // shape has to change.
    let is_only = match (old.form, new.form) {
        (Form::Handwritten, Form::Handwritten) => {
            old.label.rsplit(' ').next() == new.label.rsplit(' ').next()
        }
        _ => {
            let is_one = |node: &Node<'_>| node.is_yours() || node.name() == "PhantomData";
            is_one(old) && is_one(new) && old.form == new.form && old.of() != new.of()
        }
    };
    if !is_only {
        return String::new();
    }

    // This keeps the `struct ` in front, an `Id<Channel>` is also the end of a `MyId<Channel>`.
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

fn is_alike(old: &Node<'_>, new: &Node<'_>) -> bool {
    let old: BTreeSet<_> = old.names().into_iter().collect();
    let new = new.names();
    old.is_empty() && new.is_empty() || new.iter().any(|name| old.contains(name))
}
