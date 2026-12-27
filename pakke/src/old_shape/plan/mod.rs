mod compare;
mod fields;
mod hooks;
mod names;
mod problems;

pub use hooks::{Hook, Types};
#[cfg(feature = "std")]
pub use problems::{When, format_problems};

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

const MAX_PATHS: usize = 10_000;

const MAX_PLAN_DEPTH: usize = 4 * MAX_DEPTH;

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
        keep: bool,
        limit_problems: Vec<usize>,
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
        index: usize,
        skip: Option<usize>,
    },
    Never,
}

#[derive(Clone, Copy)]
pub struct Limit {
    pub max: usize,
    pub problem: usize,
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
    pub collision: Option<usize>,
    pub grows: usize,
}

pub struct Cases {
    pub all: Vec<Case>,
    pub default: Option<Hook>,
    pub has_new_variants: bool,
}

pub struct Case {
    pub fields: Fields,
    pub problem: Option<usize>,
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
    // Dropping a `None` loses no data, so skip the change.
    pub is_option: bool,
}

#[cfg(feature = "std")]
pub struct Rename {
    pub removed: usize,
    pub new: usize,
    pub was: String,
    pub nodes: (usize, usize),
}

pub struct KeyCollision {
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
    pub collisions: Vec<KeyCollision>,
    pub has_resets: bool,
    pub skips: bool,
    pub default_errors: Vec<String>,
    #[cfg(feature = "std")]
    pub renames: Vec<Rename>,
}
impl Plan {
    pub fn can_skip(&self) -> bool {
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

        match fields.old.get(part) {
            Some(field) => (Some(field.step), Some((fields, field.place))),
            None => (None, None),
        }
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
            !fields.new.is_empty()
                || !fields.missing.is_empty()
                || fields.old.iter().any(|field| field.change.is_some())
        };
        let mut needs_path = vec![false; self.steps.len()];
        let mut parents = vec![Vec::new(); self.steps.len()];
        for (index, step) in self.steps.iter().enumerate() {
            let mut inside = |step: usize| parents[step].push(index);
            needs_path[index] = match step {
                Step::Struct(fields) => {
                    fields.old.iter().for_each(|field| inside(field.step));
                    changes(fields)
                }
                Step::Enum(cases) => {
                    let fields = cases.all.iter().flat_map(|case| &case.fields.old);
                    fields.for_each(|field| inside(field.step));
                    cases.all.iter().any(|case| {
                        case.problem.is_some() || case.change.is_some() || changes(&case.fields)
                    })
                }
                Step::List(list) => {
                    list.items.iter().copied().for_each(inside);
                    list.limit.is_some() || list.collision.is_some()
                }
                &Step::Boxed { item, .. }
                | &Step::Wrapped { item, .. }
                | &Step::Hidden(item)
                | &Step::Array { item, .. } => {
                    inside(item);
                    false
                }
                Step::Text { limit, .. } => limit.is_some(),
                Step::Secret { limit_problems, .. } => !limit_problems.is_empty(),
                Step::Problem { .. } => true,
                Step::Number(..)
                | Step::Bytes(_)
                | Step::Handwritten { .. }
                | Step::Nothing
                | Step::Never => false,
            };
        }

        let mut pending: Vec<_> = (0..needs_path.len())
            .filter(|&index| needs_path[index])
            .collect();
        while let Some(index) = pending.pop() {
            for &holder in &parents[index] {
                if !mem::replace(&mut needs_path[holder], true) {
                    pending.push(holder);
                }
            }
        }
        needs_path
    }

    fn removed_in_key(&self, key: usize, budget: &Budget) -> Result<BTreeSet<usize>, PakError> {
        let mut removed = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![key];

        while let Some(step) = pending.pop() {
            if !seen.insert(step) {
                continue;
            }
            budget.charge(size_of::<usize>() * 4)?;

            let mut fields = |fields: &Fields| {
                for field in &fields.old {
                    match field.place {
                        Some(_) => pending.push(field.step),
                        None => removed.extend(field.change),
                    }
                }
            };
            match &self.steps[step] {
                Step::Struct(all) => fields(all),
                Step::Enum(cases) => cases.all.iter().for_each(|case| fields(&case.fields)),
                &Step::Boxed { item, .. }
                | &Step::Wrapped { item, .. }
                | &Step::Hidden(item)
                | &Step::Array { item, .. } => pending.push(item),
                Step::List(list) => pending.extend(&list.items),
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
        Ok(removed)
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
        if depth > MAX_PLAN_DEPTH {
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
            Step::Enum(cases) => {
                cases.has_new_variants || cases.all.iter().any(|case| fields(&case.fields))
            }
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
    ancestor: Option<usize>,
}

pub struct Pair {
    step: usize,
    old: usize,
    new: Option<usize>,
    // Resetting two keys to the same default would lose an entry.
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
    needs_path: BTreeSet<Key>,
    paths: usize,
    truncated: BTreeMap<Key, usize>,
    shared: BTreeSet<usize>,
    ancestors: Vec<(Key, usize, Option<usize>)>,
    names: Names<'p>,
    prefix: String,
    // Walking pairs of recursive types can overflow the stack before a pair repeats.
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
                    && (new[0].has_length() || new[0].max_len >= old[0].max_len),
                skips: types.skips(),
                has_resets: types.has_resets(),
                ..Plan::default()
            },
            links: Vec::new(),
            owners: Vec::new(),
            known: BTreeMap::new(),
            needs_path: BTreeSet::new(),
            paths: 0,
            truncated: BTreeMap::new(),
            shared: BTreeSet::new(),
            ancestors: Vec::new(),
            names: Names::new(old, new),
            prefix: String::new(),
            pairs: VecDeque::new(),
        }
    }

    // Ten fields nested six deep give a million paths. Only expand the ones we need.
    pub fn run(mut self, old: usize, new: usize, name: &str) -> Result<Plan, PakError> {
        let plan = self.compare_all(old, new, name)?;
        if self.shared.is_empty() {
            return Ok(plan);
        }

        let needs_path = plan.needs_path();
        if !self.shared.iter().any(|&step| needs_path[step]) {
            return Ok(plan);
        }

        let known = self.known.iter().filter(|(_, step)| needs_path[**step]);
        let mut planner = Self::new(self.old, self.new, self.types, self.budget);
        planner.needs_path = known.map(|(&key, _)| key).collect();
        planner.compare_all(old, new, name)
    }

    fn compare_all(&mut self, old: usize, new: usize, name: &str) -> Result<Plan, PakError> {
        self.prefix = name.to_owned();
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
            ancestor: None,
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
        let removed = self.plan.removed_in_key(key, self.budget)?;
        if removed.is_empty() {
            return Ok(());
        }

        let names: Vec<_> = removed
            .iter()
            .map(|&change| self.plan.changes[change].path.to_string())
            .collect();
        let without = names.join(" and ");
        self.budget.charge(holder.path.len() + without.len())?;

        // Byte comparison misses equal sets with different item orders.
        if holder.in_key {
            let reason = format!(
                "is in a key, and a map or a set in there has to keep everything. {without} isn't in your type, so put it there"
            );
            let problem = self.unrecoverable(holder.place.link, &holder.path, reason)?;
            let step = self.plan.steps.len();
            self.plan.steps.push(Step::Problem {
                index: problem,
                skip: None,
            });
            // Fail on the key so an empty map still loads.
            if let Step::List(list) = &mut self.plan.steps[holder.step] {
                list.items[0] = step;
            }
            return Ok(());
        }

        if let Step::List(list) = &mut self.plan.steps[holder.step] {
            list.collision = Some(self.plan.collisions.len());
        }
        let (name, what) = match self.old[holder.old].form {
            Form::Map => ("map", "keys"),
            _ => ("set", "items"),
        };
        self.plan.collisions.push(KeyCollision {
            path: match holder.path.is_empty() {
                true => name.to_owned(),
                false => holder.path,
            },
            what,
            without,
        });
        Ok(())
    }

    fn ancestor_step(&self, place: Place, key: Key) -> Option<usize> {
        let mut next = place.ancestor;
        while let Some(index) = next {
            let (outer, step, further) = self.ancestors[index];
            if outer == key {
                return Some(step);
            }
            next = further;
        }
        None
    }

    fn step(&mut self, key: Key, mut path: String, mut place: Place) -> Result<usize, PakError> {
        let needs_path = self.needs_path.contains(&key);
        let truncate_path = needs_path && self.paths >= MAX_PATHS;
        let known = if truncate_path {
            self.truncated.get(&key).copied()
        } else if needs_path {
            self.ancestor_step(place, key)
        } else {
            self.known.get(&key).copied()
        };
        if let Some(step) = known {
            self.shared.insert(step);
            return Ok(step);
        }

        self.paths += usize::from(needs_path);
        if truncate_path {
            path = String::new();
            place.link = None;
        }

        self.budget.charge(STEP_MEMORY + path.len())?;
        let step = self.plan.steps.len();
        self.plan.steps.push(Step::Never);
        self.known.entry(key).or_insert(step);
        if truncate_path {
            self.truncated.insert(key, step);
        }
        self.ancestors.push((key, step, place.ancestor));
        place.ancestor = Some(self.ancestors.len() - 1);

        let (old, new, in_key) = key;
        self.pairs.push_back(Pair {
            step,
            old,
            new,
            in_key,
            path,
            place,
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
