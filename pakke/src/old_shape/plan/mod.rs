mod compare;
mod fields;
mod hooks;
mod names;
mod problems;

pub use hooks::{Hook, Types};
#[cfg(feature = "std")]
pub use problems::{When, told};

use super::shape::{Form, Node, Number};
use crate::{MAX_DEPTH, PakChange, PakError, PakField, types::Budget};
use alloc::{
    borrow::ToOwned,
    collections::{BTreeMap, BTreeSet, VecDeque},
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::mem;
use names::Names;
use problems::{Fix, Problem};

const STEP_MEMORY: usize = 256;

const MOST_PLACES: usize = 10_000;

const DEEPEST: usize = 4 * MAX_DEPTH;

pub enum Step {
    Number(Number, Number),
    Text {
        limit: Option<Limit>,
        inline: bool,
    },
    Bytes(usize),
    Struct(Fields),
    Enum(Cases),
    Boxed {
        old: usize,
        item: usize,
        grows: Option<usize>,
    },
    Array {
        count: usize,
        item: usize,
        bits: Bits,
        list: Option<usize>,
    },
    List(List),
    Secret {
        value: usize,
        keep: bool,
        limit: Option<Limit>,
    },
    Handwritten {
        keep: bool,
    },
    Wrapped {
        item: usize,
        some: bool,
        grows: usize,
    },
    Hidden(usize),
    Nothing,
    Problem {
        why: usize,
        skip: Option<usize>,
    },
    Never,
}

#[derive(Clone, Copy)]
pub struct Limit {
    pub max: usize,
    pub why: usize,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Bits {
    Plain,
    Packed,
    Split,
    Join,
}
impl Bits {
    fn unchanged(self) -> bool {
        match self {
            Self::Plain | Self::Packed => true,
            Self::Split | Self::Join => false,
        }
    }
}

pub struct List {
    pub old: usize,
    pub items: Vec<usize>,
    pub bits: Bits,
    pub limit: Option<Limit>,
    pub inline: bool,
    pub less: Option<usize>,
    pub grows: usize,
}

pub struct Cases {
    pub all: Vec<Case>,
    pub default: Option<Hook>,
    pub more: bool,
}

pub struct Case {
    pub fields: Fields,
    pub gone: Option<usize>,
    pub change: Option<usize>,
}

pub struct Fields {
    pub tag: usize,
    pub old: Vec<Field>,
    pub new: Vec<(usize, usize)>,
    pub same: bool,
    pub missing: Vec<usize>,
    pub hook: Option<Hook>,
}
impl Fields {
    #[cold]
    pub fn blame(&self, place: Option<usize>, error: PakError) -> PakError {
        let name = self.hook.zip(place);
        match name.and_then(|(hook, place)| hook.name(self.tag, place)) {
            Some(PakField { ty, name }) => error.in_field(ty, name),
            None => error,
        }
    }
}

pub struct Field {
    pub step: usize,
    pub place: Option<usize>,
    pub change: Option<usize>,
    /// A None that's gone isn't reported, there was nothing to lose.
    pub is_option: bool,
}

#[cfg(feature = "std")]
pub struct Rename {
    pub gone: usize,
    pub new: usize,
    pub was: String,
    pub nodes: (usize, usize),
}

pub struct Less {
    pub path: String,
    pub what: &'static str,
    pub without: String,
}

#[derive(Default)]
pub struct Plan {
    pub same_bytes: bool,
    pub steps: Vec<Step>,
    pub changes: Vec<PakChange>,
    pub problems: Vec<Problem>,
    pub less: Vec<Less>,
    pub shorter: Vec<(String, usize)>,
    pub has_resets: bool,
    pub skips: bool,
    pub refused: Vec<String>,
    #[cfg(feature = "std")]
    pub renames: Vec<Rename>,
}
impl Plan {
    pub fn does_nothing(&self) -> bool {
        let grows = |step: &Step| match step {
            Step::List(list) => list.grows > 0,
            Step::Boxed { grows, .. } => *grows != Some(0),
            _ => false,
        };
        self.same_bytes && !self.steps.iter().any(grows)
    }

    pub fn inside(
        &self,
        step: Option<usize>,
        tag: usize,
        part: usize,
    ) -> (Option<usize>, Option<(&Fields, Option<usize>)>) {
        let fields = match step.map(|step| &self.steps[step]) {
            Some(Step::Struct(fields)) => fields,
            Some(Step::Enum(cases)) => match cases.all.get(tag) {
                Some(case) => &case.fields,
                None => return (None, None),
            },
            Some(&Step::Boxed { item, .. } | &Step::Array { item, .. }) => {
                return (Some(item), None);
            }
            _ => return (None, None),
        };
        let field = fields.old.get(part);
        let name = field.map(|field| (fields, field.place));
        (field.map(|field| field.step), name)
    }

    pub fn items(&self, step: Option<usize>) -> &[usize] {
        match step.map(|step| &self.steps[step]) {
            Some(Step::List(list)) => &list.items,
            _ => &[],
        }
    }

    pub fn unwrapped(&self, step: Option<usize>) -> Option<usize> {
        let mut step = step?;
        loop {
            step = match self.steps[step] {
                Step::Wrapped { item, .. } | Step::Hidden(item) => item,
                Step::Problem { skip, .. } => skip?,
                _ => return Some(step),
            };
        }
    }

    fn needs_path(&self) -> Vec<bool> {
        let changes = |fields: &Fields| {
            let mut old = fields.old.iter();
            let has_new = !fields.new.is_empty() || !fields.missing.is_empty();
            has_new || old.any(|field| field.change.is_some())
        };
        let mut placed = vec![false; self.steps.len()];
        let mut around = vec![Vec::new(); self.steps.len()];
        for (index, step) in self.steps.iter().enumerate() {
            let mut inside = |step: usize| around[step].push(index);
            placed[index] = match step {
                Step::Struct(fields) => {
                    fields.old.iter().for_each(|field| inside(field.step));
                    changes(fields)
                }
                Step::Enum(cases) => {
                    let fields = cases.all.iter().flat_map(|case| &case.fields.old);
                    fields.for_each(|field| inside(field.step));
                    cases.all.iter().any(|case| {
                        case.gone.is_some() || case.change.is_some() || changes(&case.fields)
                    })
                }
                Step::List(list) => {
                    list.items.iter().copied().for_each(inside);
                    list.limit.is_some() || list.less.is_some()
                }
                &Step::Boxed { item, .. }
                | &Step::Wrapped { item, .. }
                | &Step::Hidden(item)
                | &Step::Array { item, .. } => {
                    inside(item);
                    false
                }
                Step::Text { limit, .. } | Step::Secret { limit, .. } => limit.is_some(),
                Step::Problem { .. } => true,
                Step::Number(..)
                | Step::Bytes(_)
                | Step::Handwritten { .. }
                | Step::Nothing
                | Step::Never => false,
            };
        }

        let mut left: Vec<_> = (0..placed.len()).filter(|&index| placed[index]).collect();
        while let Some(index) = left.pop() {
            for &holder in &around[index] {
                if !mem::replace(&mut placed[holder], true) {
                    left.push(holder);
                }
            }
        }
        placed
    }

    fn removed_in_key(&self, key: usize, budget: &Budget) -> Result<BTreeSet<usize>, PakError> {
        let mut gone = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut left = vec![key];

        while let Some(step) = left.pop() {
            if !seen.insert(step) {
                continue;
            }
            budget.charge(size_of::<usize>() * 4)?;

            let mut fields = |fields: &Fields| {
                for field in &fields.old {
                    match field.place {
                        Some(_) => left.push(field.step),
                        None => gone.extend(field.change),
                    }
                }
            };
            match &self.steps[step] {
                Step::Struct(all) => fields(all),
                Step::Enum(cases) => cases.all.iter().for_each(|case| fields(&case.fields)),
                &Step::Boxed { item, .. }
                | &Step::Wrapped { item, .. }
                | &Step::Hidden(item)
                | &Step::Array { item, .. } => left.push(item),
                Step::List(list) => left.extend(&list.items),
                Step::Number(..)
                | Step::Text { .. }
                | Step::Bytes(_)
                | Step::Secret { .. }
                | Step::Handwritten { .. }
                | Step::Nothing
                | Step::Problem { .. }
                | Step::Never => {}
            }
        }
        Ok(gone)
    }

    fn trim_growth(&mut self) {
        let mut known = vec![None; self.steps.len()];
        for index in 0..self.steps.len() {
            let is_bigger = match &self.steps[index] {
                &Step::Boxed { item, .. } => self.is_bigger(item, &mut known, 0),
                Step::List(list) => {
                    let mut items = list.items.iter();
                    items.any(|&item| self.is_bigger(item, &mut known, 0))
                }
                _ => true,
            };
            if is_bigger {
                continue;
            }

            match &mut self.steps[index] {
                Step::Boxed { grows, .. } => *grows = grows.map(|_| 0),
                Step::List(list) => list.grows = 0,
                _ => {}
            }
        }
    }

    fn is_bigger(&self, step: usize, known: &mut [Option<bool>], depth: usize) -> bool {
        if let Some(known) = known[step] {
            return known;
        }
        if depth > DEEPEST {
            return true;
        }
        known[step] = Some(false);
        let depth = depth + 1;

        let mut fields = |fields: &Fields| {
            let mut old = fields.old.iter();
            !fields.new.is_empty() || old.any(|field| self.is_bigger(field.step, known, depth))
        };
        let is_bigger = match &self.steps[step] {
            Step::Struct(all) => fields(all),
            Step::Enum(cases) => cases.more || cases.all.iter().any(|case| fields(&case.fields)),
            Step::Number(old, new) => old.bits < new.bits,
            &Step::Array { item, list, .. } => list.is_some() || self.is_bigger(item, known, depth),
            Step::Boxed { grows, .. } => grows.is_none(),
            Step::Wrapped { .. } => true,
            &Step::Hidden(item) => self.is_bigger(item, known, depth),
            Step::Problem { .. } => true,
            &Step::Text { inline, .. } => inline,
            Step::List(list) => list.inline,
            Step::Bytes(_)
            | Step::Secret { .. }
            | Step::Handwritten { .. }
            | Step::Nothing
            | Step::Never => false,
        };
        known[step] = Some(is_bigger);
        is_bigger
    }
}

struct Link {
    before: Option<usize>,
    name: PakField,
    tag: usize,
}

type Key = (usize, Option<usize>, bool);

#[derive(Clone, Copy)]
struct Place {
    link: Option<usize>,
    owner: usize,
    around: Option<usize>,
}

pub struct Pair {
    step: usize,
    old: usize,
    new: Option<usize>,
    /// Two keys could reset to the same one, so nothing in a key gets a `reset`.
    in_key: bool,
    path: String,
    place: Place,
}

struct Owner {
    path: String,
    link: Option<usize>,
    old: usize,
    new: usize,
    fix: Fix,
}

pub struct Planner<'p> {
    pub old: &'p [Node<'p>],
    pub new: &'p [Node<'p>],
    pub types: &'p Types,
    pub budget: &'p Budget,
    plan: Plan,
    links: Vec<Link>,
    owners: Vec<Owner>,
    known: BTreeMap<Key, usize>,
    placed: BTreeSet<Key>,
    places: usize,
    rest: BTreeMap<Key, usize>,
    shared: BTreeSet<usize>,
    around: Vec<(Key, usize, Option<usize>)>,
    names: Names<'p>,
    called: String,
    // Two types that hold themselves can take a lot of steps to come back to where they were, so this
    // isn't recursive.
    pairs: VecDeque<Pair>,
}
impl<'p> Planner<'p> {
    pub fn new(
        old: &'p [Node<'p>],
        new: &'p [Node<'p>],
        types: &'p Types,
        budget: &'p Budget,
    ) -> Self {
        Self {
            old,
            new,
            types,
            budget,
            plan: Plan {
                same_bytes: new[0].max_items >= old[0].max_items
                    && (new[0].has_length() || new[0].max >= old[0].max),
                skips: types.skips(),
                has_resets: types.has_resets(),
                ..Plan::default()
            },
            links: Vec::new(),
            owners: Vec::new(),
            known: BTreeMap::new(),
            placed: BTreeSet::new(),
            places: 0,
            rest: BTreeMap::new(),
            shared: BTreeSet::new(),
            around: Vec::new(),
            names: Names::new(old, new),
            called: String::new(),
            pairs: VecDeque::new(),
        }
    }

    /// A type can be in a million places when a few types have ten of the next one each. So the first run
    /// does every pair once, and the second gives only the changed ones a step for every place.
    pub fn run(mut self, old: usize, new: usize, name: &str) -> Result<Plan, PakError> {
        let plan = self.compare_all(old, new, name)?;
        if self.shared.is_empty() {
            return Ok(plan);
        }

        let placed = plan.needs_path();
        if !self.shared.iter().any(|&step| placed[step]) {
            return Ok(plan);
        }

        let known = self.known.iter().filter(|(_, step)| placed[**step]);
        let mut again = Self::new(self.old, self.new, self.types, self.budget);
        again.placed = known.map(|(&key, _)| key).collect();
        again.compare_all(old, new, name)
    }

    fn compare_all(&mut self, old: usize, new: usize, name: &str) -> Result<Plan, PakError> {
        self.called = name.to_owned();
        self.owners.push(Owner {
            path: name.to_owned(),
            link: None,
            old,
            new,
            fix: Fix::Whole,
        });
        let place = Place {
            link: None,
            owner: 0,
            around: None,
        };
        self.step((old, Some(new), false), name.to_owned(), place)?;

        let mut keyed = Vec::new();
        while let Some(pair) = self.pairs.pop_front() {
            let index = pair.step;
            let step = self.compare(&pair)?;
            if let Step::List(list) = &step
                && pair.new.is_some()
                && matches!(self.old[pair.old].form, Form::Map | Form::Set)
            {
                keyed.push((list.items[0], pair));
            }
            self.plan.steps[index] = step;
        }

        for (key, holder) in keyed {
            self.check_keys(key, holder)?;
        }
        self.plan.trim_growth();
        Ok(mem::take(&mut self.plan))
    }

    fn check_keys(&mut self, key: usize, holder: Pair) -> Result<(), PakError> {
        let gone = self.plan.removed_in_key(key, self.budget)?;
        if gone.is_empty() {
            return Ok(());
        }

        let names = gone
            .iter()
            .map(|&gone| self.plan.changes[gone].path.to_string());
        let names: Vec<_> = names.collect();
        let without = names.join(" and ");
        self.budget.charge(holder.path.len() + without.len())?;

        // Keys get compared by their bytes, and a set in a key can have the same items in another order.
        if holder.in_key {
            let why = format!(
                "is in a key, and a map or a set in there has to keep everything. {without} isn't in your type, so put it there"
            );
            let why = self.hopeless(holder.place.link, &holder.path, why)?;
            let step = self.plan.steps.len();
            self.plan.steps.push(Step::Problem { why, skip: None });
            // The problem goes on the keys, so an empty map still loads.
            if let Step::List(list) = &mut self.plan.steps[holder.step] {
                list.items[0] = step;
            }
            return Ok(());
        }

        if let Step::List(list) = &mut self.plan.steps[holder.step] {
            list.less = Some(self.plan.less.len());
        }
        let (name, what) = match self.old[holder.old].form {
            Form::Map => ("map", "keys"),
            _ => ("set", "items"),
        };
        self.plan.less.push(Less {
            path: match holder.path.is_empty() {
                true => name.to_owned(),
                false => holder.path,
            },
            what,
            without,
        });
        Ok(())
    }

    fn is_in(&self, place: Place, key: Key) -> Option<usize> {
        let mut next = place.around;
        while let Some(around) = next {
            let (outer, step, further) = self.around[around];
            if outer == key {
                return Some(step);
            }
            next = further;
        }
        None
    }

    fn step(&mut self, key: Key, path: String, place: Place) -> Result<usize, PakError> {
        let is_placed = self.placed.contains(&key);
        let is_rest = is_placed && self.places >= MOST_PLACES;
        let known = match (is_rest, is_placed) {
            (true, _) => self.rest.get(&key).copied(),
            (false, true) => self.is_in(place, key),
            (false, false) => self.known.get(&key).copied(),
        };
        if let Some(step) = known {
            self.shared.insert(step);
            return Ok(step);
        }
        self.places += usize::from(is_placed);
        let (path, place) = match is_rest {
            true => {
                let place = Place {
                    link: None,
                    ..place
                };
                (String::new(), place)
            }
            false => (path, place),
        };

        self.budget.charge(STEP_MEMORY + path.len())?;
        let step = self.plan.steps.len();
        self.plan.steps.push(Step::Never);
        self.known.entry(key).or_insert(step);
        if is_rest {
            self.rest.insert(key, step);
        }
        self.around.push((key, step, place.around));
        let (old, new, in_key) = key;
        self.pairs.push_back(Pair {
            step,
            old,
            new,
            in_key,
            path,
            place: Place {
                around: Some(self.around.len() - 1),
                ..place
            },
        });
        Ok(step)
    }

    fn link(&mut self, before: Option<usize>, name: Option<PakField>, tag: usize) -> Option<usize> {
        let Some(name) = name else {
            return before;
        };
        self.links.push(Link { before, name, tag });
        Some(self.links.len() - 1)
    }
}

fn join(pair: &Pair, path: &str, name: &str) -> String {
    if pair.new.is_none() {
        return path.to_owned();
    }
    if name.is_empty() {
        return pair.path.clone();
    }
    format!("{path}.{name}")
}
