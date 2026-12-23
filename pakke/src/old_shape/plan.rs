use super::shape::{Form, MOVED, Node, Number, Part, Variant, What};
use crate::{
    Defaults, Kind, Pak, PakError, PakField, Parts, Reader, Slots, Walk,
    table::{Columns, Group},
    types::Budget,
};
#[cfg(feature = "std")]
use crate::{Encode, Shape, Writer, explain::reason};
use alloc::{
    borrow::ToOwned,
    collections::{BTreeMap, BTreeSet, VecDeque},
    format,
    string::String,
    vec,
    vec::{IntoIter, Vec},
};
#[cfg(feature = "std")]
use core::fmt::{Arguments, Display};
use core::mem;
#[cfg(feature = "std")]
use std::panic::{AssertUnwindSafe, catch_unwind};

/// What a pair of types counts for while we compare them.
const STEP_MEMORY: usize = 256;

/// How to get from the old bytes of a type to the ones it has now.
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
        /// The same as in [`List`], `None` when it isn't in a Box anymore.
        grows: Option<usize>,
    },
    Array {
        count: usize,
        item: usize,
        /// Bools that aren't in a table are bits.
        bits: bool,
        joins: bool,
        /// It's a `Vec` now, and that starts with how many there are. With what each of them takes.
        list: Option<usize>,
    },
    List(List),
    Secret {
        keep: bool,
    },
    Handwritten(Skip),
    /// There's an Option or a Box around it now.
    Wrapped {
        item: usize,
        some: bool,
        /// What the Box takes.
        grows: usize,
    },
    /// It's gone and there were never any bytes for it.
    Nothing,
    /// The type has no place for this one, but there can be a default around it that takes over.
    Problem {
        /// In [`Plan::problems`].
        why: usize,
        /// `None` when a default can't help.
        skip: Option<usize>,
    },
    /// We didn't get to it yet.
    Never,
}

/// Less fits in there than before, and then a default can take over for what's too long.
#[derive(Clone, Copy)]
pub struct Limit {
    pub max: usize,
    /// In [`Plan::problems`].
    pub why: usize,
}

/// Also for a set, and for a map with two things in each item.
pub struct List {
    pub old: usize,
    pub items: Vec<usize>,
    pub bits: bool,
    /// They weren't bits before.
    pub joins: bool,
    pub limit: Option<Limit>,
    /// It's an `ArrayVec` now, so all of it is right in there.
    pub inline: bool,
    /// Two of its keys can be the same now, this is what they have less in [`Plan::less`].
    pub less: Option<usize>,
    /// What an item takes now when that's more than before, the old bytes didn't pay for it.
    pub grows: usize,
}

pub struct Cases {
    pub all: Vec<Case>,
    /// The enum has a default, with its name in [`Plan::changes`].
    pub default: Option<(Hook, usize)>,
    /// There are new variants, and one of those can be a lot bigger.
    pub more: bool,
}

pub struct Case {
    pub fields: Fields,
    /// The variant is gone, so its fields only get skipped.
    pub gone: Option<usize>,
    /// Its name in the changes, for when the default takes its place.
    pub change: Option<usize>,
}

pub struct Fields {
    /// The variant it is now.
    pub tag: usize,
    /// In the order of the file.
    pub old: Vec<Field>,
    /// The ones that get their default, and their names in the changes.
    pub new: Vec<(usize, usize)>,
    /// Nothing new or gone and nothing moved.
    pub same: bool,
    /// New ones without a default, with their problems. Those of a tuple are a problem of the whole tuple.
    pub missing: Vec<(Option<usize>, usize)>,
    /// `None` when it's gone.
    pub hook: Option<Hook>,
}
impl Fields {
    /// Says which field it was, with the names decode has for them. A gone one doesn't have those.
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
    /// The place it has now, `None` when it's gone.
    pub place: Option<usize>,
    /// Its name in the changes when it's gone. One with a default can lose what it had, then it's
    /// this one and the next.
    pub change: Option<usize>,
    /// It was an Option, and a None that's gone isn't something to lose.
    pub is_option: bool,
}

/// Reads a value and throws it away, only the type itself knows how long a handwritten one is.
pub type Skip = fn(&mut Reader<'_>) -> Result<(), PakError>;

/// What came out of making a default.
#[cfg_attr(not(feature = "std"), allow(dead_code))]
pub enum Tried {
    Fine,
    Refused(String),
    Panicked,
}

/// The variant, the field and what it was called.
type Was = &'static [(usize, usize, &'static str)];

/// What a type can do that isn't in the text of its shape.
#[derive(Clone, Copy)]
pub struct Hook {
    skip: Skip,
    places: &'static [(usize, usize)],
    /// Makes the default for one of those. Only a test does, that has the time.
    tries: fn(&Self, (usize, usize)) -> Tried,
    pub defaults: fn(&mut Defaults<'_>) -> Result<(), PakError>,
    columns: Columns,
    was: Was,
    /// It has a field that takes memory and isn't in the bytes, and nothing says how big that was before.
    pub skips: bool,
}
impl Hook {
    fn of<T: Pak>() -> Self {
        Self {
            skip: |reader| {
                let mut value = T::get_from(reader).map_err(|failed| reader.why(failed))?;
                value.wipe(true);
                Ok(())
            },
            places: T::DEFAULTS,
            tries: |_, _| Tried::Fine,
            defaults: T::defaults,
            columns: T::columns,
            was: T::WAS,
            skips: T::SKIPS,
        }
    }

    /// For somebody who only asks what would happen, with this nothing gets read.
    #[cfg(feature = "std")]
    fn sent<T: Encode>() -> Self {
        Self {
            skip: |_| Ok(()),
            places: T::DEFAULTS,
            tries: Self::try_default,
            defaults: T::own_defaults,
            columns: T::columns,
            was: T::WAS,
            skips: T::SKIPS,
        }
    }

    /// One that needs a type parameter can't be made here, that's fine too.
    #[cfg(feature = "std")]
    fn try_default(&self, (variant, field): (usize, usize)) -> Tried {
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
        // One that needs something from `main` panics in a test, and that isn't what the test is about.
        let made = catch_unwind(AssertUnwindSafe(|| (self.defaults)(&mut defaults)));
        match made {
            Ok(Ok(())) => Tried::Fine,
            Ok(Err(error)) => Tried::Refused(match error.field() {
                Some(field) => format!("{field}, {}", reason(&error)),
                None => reason(&error),
            }),
            Err(_) => Tried::Panicked,
        }
    }

    fn name(&self, variant: usize, field: usize) -> Option<PakField> {
        let mut name = Name {
            variant,
            field,
            found: None,
        };
        (self.columns)(&mut name);
        name.found
    }

    fn row(&self) -> usize {
        let mut row = Row(0);
        (self.columns)(&mut row);
        row.0
    }

    /// Only the ones with a derive can have a default, and those say their whole path.
    fn is_derived(&self) -> bool {
        self.name(0, 0).is_none_or(|name| name.ty.contains("::"))
    }

    /// One for each node of `T`. Secrets get copied without looking at them, so there's none for what's in those.
    pub fn all<T: Pak>(nodes: &[Node<'_>]) -> Types {
        let mut hooks = Hooks::new(nodes);
        hooks.part::<T>();
        hooks.types
    }

    /// `None` when there's something in it that can only be sent.
    #[cfg(feature = "std")]
    pub fn all_sent<T: Encode>(nodes: &[Node<'_>]) -> Option<Types> {
        let mut hooks = Hooks::new(nodes);
        hooks.item::<T>("");
        (!hooks.sent_only).then_some(hooks.types)
    }
}

/// The names of the fields are only in the shape and in what tables use for their errors, and the
/// ones in the shape don't live long enough.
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

/// How much memory a list or a Box needs for each of its items.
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

/// What the types know about each node.
pub struct Types {
    pub hooks: Vec<Option<Hook>>,
    /// Also for what's in a secret, a name doesn't give anything away.
    was: Vec<Option<Was>>,
}
impl Types {
    pub fn skips(&self) -> bool {
        self.hooks.iter().flatten().any(|hook| hook.skips)
    }
}

struct Hooks<'n> {
    nodes: &'n [Node<'n>],
    types: Types,
    /// The ones in the type we're in.
    parts: IntoIter<usize>,
    in_secret: bool,
    #[cfg(feature = "std")]
    sent_only: bool,
}
impl<'n> Hooks<'n> {
    fn new(nodes: &'n [Node<'n>]) -> Self {
        Self {
            nodes,
            types: Types {
                hooks: vec![None; nodes.len()],
                was: vec![None; nodes.len()],
            },
            parts: vec![0].into_iter(),
            in_secret: false,
            #[cfg(feature = "std")]
            sent_only: false,
        }
    }

    fn next(&mut self, hook: Hook, is_secret: bool, inside: fn(&mut Self)) {
        let Some(mut index) = self.parts.next() else {
            return;
        };
        let known = match self.in_secret {
            true => self.types.was[index].is_some(),
            false => self.types.hooks[index].is_some(),
        };
        if known {
            return;
        }

        let outside = self.in_secret;
        if !outside {
            self.types.hooks[index] = Some(hook);
        }
        if self.nodes[index].form == Form::Secret {
            self.in_secret = true;
            // With `#[pak(secret)]` on the type it's the secret and also what's in there.
            if is_secret {
                index = self.nodes[index].parts()[0].node;
            }
        }
        self.types.was[index] = Some(hook.was);

        let parts = self.nodes[index].variants.iter();
        let parts = parts.flat_map(|variant| &variant.parts);
        let parts: Vec<_> = parts.map(|part| part.node).collect();
        let outer = mem::replace(&mut self.parts, parts.into_iter());
        inside(self);

        self.parts = outer;
        self.in_secret = outside;
    }
}
impl Parts for Hooks<'_> {
    fn part<T: Pak>(&mut self) {
        self.next(Hook::of::<T>(), T::SECRET, T::parts);
    }
}
#[cfg(feature = "std")]
impl Shape for Hooks<'_> {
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

#[derive(Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Everything that can be new or gone, a file only has some of it.
    pub changes: Vec<Change>,
    pub problems: Vec<Problem>,
    /// The maps and sets whose keys have a field less now.
    pub less: Vec<Less>,
    /// What can be too long in a secret now, with how much still fits.
    pub shorter: Vec<(String, usize)>,
    /// Somewhere in the type there's a [`Hook::skips`].
    pub skips: bool,
    /// The defaults that can't be sent, so they can't take over for anything.
    pub refused: Vec<String>,
}

pub struct Change {
    pub path: String,
    pub is_new: bool,
}

pub struct Less {
    pub path: String,
    /// Keys or items.
    pub what: &'static str,
    /// The fields that are gone.
    pub without: String,
}

/// Why the old type can't become the new one.
pub struct Problem {
    pub field: String,
    pub why: String,
    /// The same field, the way the error from decode has it.
    path: Vec<PakField>,
    /// What an old file has when it runs into this, if that's not the field.
    holder: Option<String>,
    /// Nobody around it knows its name, so it has to say that itself.
    nameless: bool,
    /// No default can take over.
    pub hopeless: bool,
    /// It's only one when there's more than this in it.
    pub max: Option<usize>,
}
impl Problem {
    pub fn text(&self) -> String {
        match self.field.as_str() {
            "" => self.why.clone(),
            field => format!("{field}, {}", self.why),
        }
    }

    /// For the end of "but not one with".
    #[cfg(feature = "std")]
    pub fn in_file(&self) -> String {
        match (&self.holder, self.max) {
            (Some(holder), _) => holder.clone(),
            (None, Some(max)) => format!("more than {max} in {}", self.field),
            (None, None) => self.text(),
        }
    }

    /// For what a default at `path` takes the place of.
    #[cfg(feature = "std")]
    pub fn when(&self, path: &str) -> String {
        let field = &self.field;
        match (self.max, field == path) {
            (Some(max), true) => format!("there's more than {max} in it"),
            (Some(max), false) => format!("there's more than {max} in {field}"),
            (None, true) => "there's something in it".to_owned(),
            (None, false) => format!("{field} is in it"),
        }
    }

    /// When it's in the bytes, everything around it adds its own name.
    pub fn here(&self) -> PakError {
        PakError::new(match self.nameless {
            true => self.text(),
            false => self.why.clone(),
        })
    }

    /// When it's in every message.
    pub fn everywhere(&self) -> PakError {
        let mut error = match self.path.is_empty() {
            true => PakError::new(self.text()),
            false => self.here(),
        };
        error.0.path.clone_from(&self.path);
        error
    }
}

/// What comes out of going through the whole plan.
#[derive(Default)]
pub struct Found {
    /// With whether it's in every message.
    pub problems: BTreeMap<usize, bool>,
    /// The changes where something can get lost, with the problem that has to be in there for it. It
    /// always happens without one.
    pub gone: BTreeSet<(usize, Option<usize>)>,
}

/// A step on the way through the plan.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Visit {
    step: usize,
    /// Every message has it.
    always: bool,
    /// The default around it, by what's gone when that takes over.
    default: Option<usize>,
    /// Everything with that default has it.
    certain: bool,
}
impl Visit {
    fn maybe(self) -> Self {
        Self {
            always: false,
            certain: false,
            ..self
        }
    }

    fn with_default(self, change: Option<usize>) -> Self {
        match change {
            Some(_) => Self {
                default: change,
                certain: true,
                ..self
            },
            None => self,
        }
    }
}

impl Plan {
    /// The first problem that's in every message, then there's no use in reading one.
    pub fn stuck(&self, budget: &Budget) -> Result<Option<&Problem>, PakError> {
        let found = self.find(true, budget)?;
        let mut problems = found.problems.iter();
        let first = problems.find(|&(_, &always)| always);
        Ok(first.map(|(&problem, _)| &self.problems[problem]))
    }

    /// Goes from the top to everything that can be in a message, or only to what's in all of them.
    pub fn find(&self, always: bool, budget: &Budget) -> Result<Found, PakError> {
        let mut found = Found::default();
        let mut seen = BTreeSet::new();
        let mut left = vec![Visit {
            step: 0,
            always: true,
            default: None,
            certain: false,
        }];

        while let Some(visit) = left.pop() {
            if always && !visit.always || !seen.insert(visit) {
                continue;
            }
            budget.charge(size_of::<Visit>() * 4)?;

            match &self.steps[visit.step] {
                Step::Struct(fields) => self.find_fields(fields, visit, &mut found, &mut left),
                Step::Enum(cases) => {
                    // When all of them are gone no file can be read, but which one it was only the bytes know.
                    let all_gone = !always && cases.all.iter().all(|case| case.gone.is_some());
                    let visit = match cases.all.len() {
                        1 => visit,
                        _ if all_gone => visit,
                        _ => visit.maybe(),
                    };
                    for case in &cases.all {
                        let visit = visit.with_default(case.change);
                        if let Some(problem) = case.gone {
                            self.find_problem(problem, visit, &mut found);
                        }
                        self.find_fields(&case.fields, visit, &mut found, &mut left);
                    }
                }
                &Step::Boxed { item: step, .. } | &Step::Wrapped { item: step, .. } => {
                    left.push(Visit { step, ..visit });
                }
                &Step::Array { count, item, .. } => {
                    if count > 0 {
                        left.push(Visit {
                            step: item,
                            ..visit
                        });
                    }
                }
                Step::List(list) => {
                    if let Some(limit) = list.limit {
                        self.find_problem(limit.why, visit.maybe(), &mut found);
                    }
                    left.extend(list.items.iter().map(|&step| Visit {
                        step,
                        ..visit.maybe()
                    }));
                }
                Step::Text {
                    limit: Some(limit), ..
                } => {
                    self.find_problem(limit.why, visit.maybe(), &mut found);
                }
                &Step::Problem { why, skip } => {
                    self.find_problem(why, visit, &mut found);
                    if visit.default.is_some() {
                        left.extend(skip.map(|step| Visit { step, ..visit }));
                    }
                }
                Step::Number(..)
                | Step::Text { limit: None, .. }
                | Step::Bytes(_)
                | Step::Secret { .. }
                | Step::Handwritten(_)
                | Step::Nothing
                | Step::Never => {}
            }
        }
        Ok(found)
    }

    fn find_fields(&self, fields: &Fields, visit: Visit, found: &mut Found, left: &mut Vec<Visit>) {
        for &(_, problem) in &fields.missing {
            self.find_problem(problem, visit, found);
        }

        for field in &fields.old {
            let visit = match (field.place, field.change) {
                (Some(_), change) => visit.with_default(change),
                (None, Some(gone)) => {
                    found.gone.insert((gone, None));
                    visit
                }
                (None, None) => visit,
            };
            left.push(Visit {
                step: field.step,
                ..visit
            });
        }
    }

    /// The step for a part of the type that `step` is for, and the field it is. For an enum it's in the variant `tag`.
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

    /// Without what's new around it or in its place, those have the same bytes in front of them.
    pub fn unwrapped(&self, step: Option<usize>) -> Option<usize> {
        let mut step = step?;
        loop {
            step = match self.steps[step] {
                Step::Wrapped { item, .. } => item,
                Step::Problem { skip, .. } => skip?,
                _ => return Some(step),
            };
        }
    }

    /// Only the lists whose items really got bigger should ask for more memory.
    fn keep_growing(&mut self) {
        let mut known = vec![None; self.steps.len()];
        for index in 0..self.steps.len() {
            let is_bigger = match &self.steps[index] {
                &Step::Boxed { item, .. } => self.is_bigger(item, &mut known),
                Step::List(list) => {
                    let mut items = list.items.iter();
                    items.any(|&item| self.is_bigger(item, &mut known))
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

    /// Whether it takes more room now, without what's in the lists and boxes in it.
    fn is_bigger(&self, step: usize, known: &mut [Option<bool>]) -> bool {
        if let Some(known) = known[step] {
            return known;
        }
        known[step] = Some(false);

        let mut fields = |fields: &Fields| {
            let mut old = fields.old.iter();
            !fields.new.is_empty() || old.any(|field| self.is_bigger(field.step, known))
        };
        let is_bigger = match &self.steps[step] {
            Step::Struct(all) => fields(all),
            Step::Enum(cases) => cases.more || cases.all.iter().any(|case| fields(&case.fields)),
            Step::Number(old, new) => old.bits < new.bits,
            &Step::Array { item, list, .. } => list.is_some() || self.is_bigger(item, known),
            // What was behind the pointer can be right here now.
            Step::Boxed { grows, .. } => grows.is_none(),
            Step::Wrapped { .. } => true,
            Step::Problem { .. } => true,
            &Step::Text { inline, .. } => inline,
            Step::List(list) => list.inline,
            Step::Bytes(_)
            | Step::Secret { .. }
            | Step::Handwritten(_)
            | Step::Nothing
            | Step::Never => false,
        };
        known[step] = Some(is_bigger);
        is_bigger
    }

    fn find_problem(&self, problem: usize, visit: Visit, found: &mut Found) {
        match visit.default {
            Some(gone) if !self.problems[problem].hopeless => {
                found
                    .gone
                    .insert((gone, (!visit.certain).then_some(problem)));
            }
            _ => *found.problems.entry(problem).or_default() |= visit.always,
        }
    }

    /// The fields that are gone from a key.
    fn gone_in(&self, key: usize, budget: &Budget) -> Result<BTreeSet<usize>, PakError> {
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
                | &Step::Array { item, .. } => left.push(item),
                Step::List(list) => left.extend(&list.items),
                Step::Number(..)
                | Step::Text { .. }
                | Step::Bytes(_)
                | Step::Secret { .. }
                | Step::Handwritten(_)
                | Step::Nothing
                | Step::Problem { .. }
                | Step::Never => {}
            }
        }
        Ok(gone)
    }
}

/// A field we went through to get somewhere.
struct Link {
    /// The one before it, in [`Planner::links`].
    before: Option<usize>,
    name: PakField,
}

/// Two types that we still have to compare.
struct Pair {
    step: usize,
    old: usize,
    /// `None` for something that's gone, it only has to be skipped.
    new: Option<usize>,
    /// With a default two keys would turn into the same one, so in there nobody gets one.
    in_key: bool,
    path: String,
    link: Option<usize>,
}

pub struct Planner<'p> {
    pub old: &'p [Node<'p>],
    pub new: &'p [Node<'p>],
    pub types: &'p Types,
    pub budget: &'p Budget,
    plan: Plan,
    links: Vec<Link>,
    known: BTreeMap<(usize, Option<usize>, bool), usize>,
    names: Names<'p>,
    // Two types that hold themselves can take a lot of steps to come back to where they were, so
    // this isn't recursive.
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
                skips: types.skips(),
                ..Plan::default()
            },
            links: Vec::new(),
            known: BTreeMap::new(),
            names: Names::new(old, new, &types.hooks),
            pairs: VecDeque::new(),
        }
    }

    pub fn run(mut self) -> Result<Plan, PakError> {
        self.step(0, Some(0), false, String::new(), None)?;
        let mut keyed = Vec::new();
        while let Some(pair) = self.pairs.pop_front() {
            let index = pair.step;
            let form = self.old[pair.old].form;
            let holder = match (form, pair.new) {
                (Form::Map | Form::Set, Some(_)) => Some(Pair {
                    path: pair.path.clone(),
                    ..pair
                }),
                _ => None,
            };

            let step = self.compare(&pair)?;
            if let (Step::List(list), Some(holder)) = (&step, holder) {
                keyed.push((list.items[0], holder));
            }
            self.plan.steps[index] = step;
        }

        for (key, holder) in keyed {
            self.less(key, holder)?;
        }
        self.plan.keep_growing();
        Ok(self.plan)
    }

    /// A map whose keys have a field less has to look if they're still different.
    fn less(&mut self, key: usize, holder: Pair) -> Result<(), PakError> {
        let gone = self.plan.gone_in(key, self.budget)?;
        if gone.is_empty() {
            return Ok(());
        }

        let names = gone
            .iter()
            .map(|&gone| self.plan.changes[gone].path.as_str());
        let names: Vec<_> = names.collect();
        let without = names.join(" and ");
        self.budget.charge(holder.path.len() + without.len())?;

        // Two of the same can have another order now, and the bytes don't show that they're the same.
        if holder.in_key {
            let why = format!(
                "nothing can go from a map or a set that's in a key itself, and {without} did"
            );
            let problem = self.hopeless(&holder, &holder.path, why)?;
            let step = self.plan.steps.len();
            self.plan.steps.push(problem);
            // An empty one is still fine.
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

    fn step(
        &mut self,
        old: usize,
        new: Option<usize>,
        in_key: bool,
        path: String,
        link: Option<usize>,
    ) -> Result<usize, PakError> {
        let key = (old, new, in_key);
        if let Some(&step) = self.known.get(&key) {
            return Ok(step);
        }

        self.budget.charge(STEP_MEMORY + path.len())?;
        let step = self.plan.steps.len();
        self.plan.steps.push(Step::Never);
        self.known.insert(key, step);
        self.pairs.push_back(Pair {
            step,
            old,
            new,
            in_key,
            path,
            link,
        });
        Ok(step)
    }

    fn compare(&mut self, pair: &Pair) -> Result<Step, PakError> {
        let old = &self.old[pair.old];
        let new = match pair.new {
            Some(new) => &self.new[new],
            None => old,
        };
        if pair.new.is_none() && old.is_nothing() {
            return Ok(Step::Nothing);
        }

        let path = match (pair.path.as_str(), new.form) {
            ("", Form::Struct | Form::Enum) => new.name(),
            ("", Form::Map) => "map",
            (path, _) => path,
        };
        let limit = match new.form {
            _ if new.max >= old.max || old.form != new.form => None,
            Form::Text | Form::List => {
                let path = if path.is_empty() { new.label } else { path };
                let why = self.problem_at(pair.link, path, String::new(), pair.in_key)?;
                self.plan.problems[why].max = Some(new.max);
                Some(Limit { max: new.max, why })
            }
            _ => {
                self.shorter(path, new);
                None
            }
        };

        let bits = has_bools(self.old, old);
        let joins = pair.new.is_some() && !bits && has_bools(self.new, new);
        Ok(match (old.form, new.form) {
            (Form::Number(old), Form::Number(new)) if old.fits(new) => Step::Number(old, new),
            (Form::Text, Form::Text) => Step::Text {
                limit,
                inline: new.is_inline() && old.label != new.label,
            },
            (Form::Bytes(count), Form::Bytes(_)) if old.label == new.label => Step::Bytes(count),
            (Form::Struct, Form::Struct) => {
                let (before, now) = (&old.variants[0], &new.variants[0]);
                let places = self.places(pair.new, before, now, 0)?;
                let is_same = pair.new.is_none_or(|new| {
                    self.is_same_struct((pair.old, new), is_outermost(pair), &places)
                });
                match mixed_up(&before.parts, &now.parts, &places) {
                    _ if !is_same => self.problem(pair, path, not_the_same(old, new))?,
                    Some(why) => self.problem(pair, path, why)?,
                    None => Step::Struct(self.fields(pair, path, (before, now), 0, &places)?),
                }
            }
            (Form::Enum, Form::Enum)
                if pair.new.is_some()
                    && old.is_option()
                    && options(self.old, old) < options(self.new, new) =>
            {
                let why = "it's an Option in an Option now, so a None could be either of them";
                self.problem(pair, path, why.to_owned())?
            }
            (Form::Enum, Form::Enum)
                if old.label == new.label
                    || pair.new.is_some_and(|new| self.can_be((pair.old, new))) =>
            {
                Step::Enum(self.variants(pair, path, old, new)?)
            }
            // In a Box there can already be an Option, that one only comes out of it.
            (_, Form::Enum)
                if new.is_option() && (old.form != Form::Boxed || options(self.old, old) == 0) =>
            {
                let item = Some(new.variants[1].parts[0].node);
                Step::Wrapped {
                    item: self.step(pair.old, item, pair.in_key, pair.path.clone(), pair.link)?,
                    some: true,
                    grows: 0,
                }
            }
            (Form::Boxed, Form::Boxed) => {
                let item = pair.new.map(|_| new.parts()[0].node);
                let old = old.parts()[0].node;
                Step::Boxed {
                    old: pair.old,
                    item: self.step(old, item, pair.in_key, pair.path.clone(), pair.link)?,
                    grows: Some(self.row(pair)),
                }
            }
            (_, Form::Boxed) => {
                let item = Some(new.parts()[0].node);
                Step::Wrapped {
                    item: self.step(pair.old, item, pair.in_key, pair.path.clone(), pair.link)?,
                    some: false,
                    grows: self.row(pair),
                }
            }
            (Form::Boxed, _) => {
                let old = old.parts()[0].node;
                Step::Boxed {
                    old: pair.old,
                    item: self.step(old, pair.new, pair.in_key, pair.path.clone(), pair.link)?,
                    grows: None,
                }
            }
            (Form::Array(count), Form::Array(other)) if count == other => Step::Array {
                count,
                item: self.items(pair, path, old, new)?[0],
                bits,
                joins,
                list: None,
            },
            (Form::Array(count), Form::List) if count <= new.max => Step::Array {
                count,
                item: self.items(pair, path, old, new)?[0],
                bits,
                joins,
                list: Some(self.row(pair)),
            },
            (Form::Array(count), Form::List) => {
                let why = format!("there's {count} in it and only {} fit now", new.max);
                self.problem(pair, path, why)?
            }
            (Form::List, Form::List) | (Form::Set, Form::Set) | (Form::Map, Form::Map) => {
                Step::List(List {
                    old: pair.old,
                    items: self.items(pair, path, old, new)?,
                    bits,
                    joins,
                    limit,
                    inline: new.is_inline() && old.label != new.label,
                    less: None,
                    grows: self.row(pair),
                })
            }
            (Form::Secret, Form::Secret) => {
                let changed = match pair.new {
                    Some(_) => self.changed_in_secret(pair, old, new)?,
                    None => None,
                };
                match changed {
                    Some(why) => self.hopeless(pair, path, why)?,
                    None => Step::Secret {
                        keep: pair.new.is_some(),
                    },
                }
            }
            (Form::Handwritten, Form::Handwritten) if self.names.is_same(old.label, new.label) => {
                match self.skip(pair) {
                    Some(skip) => Step::Handwritten(skip),
                    None => {
                        let label = old.label;
                        let others = match self.names.others(label).as_slice() {
                            [] => "so nobody knows how to skip it".to_owned(),
                            others => {
                                let others = others.join(" or ");
                                format!("and nobody can tell if it's {others} now")
                            }
                        };
                        let why = format!(
                            "{label} is handwritten and gone, {others}. Read it with an old type that still has it"
                        );
                        let step = self.hopeless(pair, path, why)?;
                        if let Some(problem) = self.plan.problems.last_mut() {
                            problem.nameless = true;
                        }
                        step
                    }
                }
            }
            _ => {
                let why = not_the_same(old, new);
                self.problem(pair, path, why)?
            }
        })
    }

    /// If this one has a default, and the reason when it does and can't be sent.
    fn default(&mut self, hook: &Hook, place: (usize, usize), path: &str) -> Result<bool, String> {
        if !hook.places.contains(&place) {
            return Ok(false);
        }

        match (hook.tries)(hook, place) {
            Tried::Fine => {}
            Tried::Refused(why) => return Err(why),
            Tried::Panicked => {
                let refused = format!(
                    "The default of {path} panics in this test, so nobody knows if it can be sent"
                );
                self.plan.refused.push(refused);
            }
        }
        Ok(true)
    }

    fn has_default(&mut self, hook: &Hook, place: (usize, usize), path: &str) -> bool {
        self.default(hook, place, path).unwrap_or_else(|why| {
            let refused = format!("The default of {path} can't be sent, {why}");
            self.plan.refused.push(refused);
            false
        })
    }

    fn shorter(&mut self, path: &str, new: &Node<'_>) {
        let path = if path.is_empty() { new.label } else { path };
        self.plan.shorter.push((path.to_owned(), new.max));
    }

    /// Without names in there a `Kmh(f32)` and a `Mph(f32)` only differ in what they're called. The outermost one can
    /// have any name, whoever reads a `Save` as an `OldSave` said so.
    fn is_same_struct(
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

    /// Yours can have another name now, but not something else in its `<>`. Nobody gives the ones from std another
    /// name, and a `Range` has the same fields as a `RangeInclusive`.
    fn can_be(&self, pair: (usize, usize)) -> bool {
        let (old, new) = (&self.old[pair.0], &self.new[pair.1]);
        let is_same = old.of() == new.of() || old.of().is_empty() && self.was_called(pair);
        old.is_yours() && new.is_yours() && is_same
    }

    fn was_called(&self, (old, new): (usize, usize)) -> bool {
        let (tag, field) = Defaults::WHOLE;
        let name = self.old[old].name();
        self.was(new, tag, field).any(|was| was == name)
    }

    /// What this one was called before.
    fn was(&self, new: usize, tag: usize, field: usize) -> impl Iterator<Item = &'static str> {
        let was = self.types.was[new].unwrap_or_default().iter();
        was.filter(move |was| (was.0, was.1) == (tag, field))
            .map(|was| was.2)
    }

    /// Which of the new fields each of the old ones is, with the node of the new type.
    fn places(
        &self,
        now: Option<usize>,
        old: &Variant<'_>,
        new: &Variant<'_>,
        tag: usize,
    ) -> Result<Vec<Option<usize>>, PakError> {
        let [old, new] = [old, new].map(|variant| variant.parts.iter().map(|part| part.name));
        self.find(old.collect(), new.collect(), |index| {
            now.map(|now| self.was(now, tag, index))
        })
    }

    fn variant_places(
        &self,
        now: Option<usize>,
        old: &Node<'_>,
        new: &Node<'_>,
    ) -> Result<Vec<Option<usize>>, PakError> {
        let [old, new] = [old, new].map(|node| node.variants.iter().map(|variant| variant.name));
        self.find(old.collect(), new.collect(), |tag| {
            now.map(|now| self.was(now, tag, Defaults::VARIANT))
        })
    }

    /// When `a` is `b` now, somebody can add another `a` later. So in a file without a `b` its `a` goes to the `b`, and
    /// the `a` from today can still be one that was called something else.
    fn find<I: Iterator<Item = &'static str>>(
        &self,
        old: Vec<&str>,
        new: Vec<&str>,
        was: impl Fn(usize) -> Option<I>,
    ) -> Result<Vec<Option<usize>>, PakError> {
        self.budget.charge(old.len().saturating_mul(new.len()))?;

        // Two parts without a name are only the same one when they're in the same place.
        let place = |(index, name): (usize, &&str)| match new.get(index) == Some(name) {
            true => Some(index),
            false => new.iter().position(|new| new == name),
        };
        let mut places: Vec<_> = old.iter().enumerate().map(place).collect();
        let is_new = |index: &usize| !places.contains(&Some(*index));
        let mut left: Vec<_> = (0..new.len()).filter(is_new).collect();
        while let Some(index) = left.pop() {
            let mut names = was(index).into_iter().flatten();
            let from = names.find_map(|name| old.iter().position(|old| *old == name));
            if let Some(from) = from {
                left.extend(places[from].replace(index));
            }
        }
        Ok(places)
    }

    /// What each item of a list or a Box takes in the program now.
    fn row(&self, pair: &Pair) -> usize {
        let hook = pair.new.and_then(|new| self.types.hooks[new]);
        hook.map_or(0, |hook| hook.row())
    }

    /// Nobody looks into a secret, so it's all of it or nothing.
    fn changed_in_secret(
        &mut self,
        outside: &Pair,
        old: &Node<'p>,
        new: &Node<'p>,
    ) -> Result<Option<String>, PakError> {
        let why = "a secret can only be read when nothing in it changed";
        let first = (old.parts()[0].node, new.parts()[0].node);
        let mut seen = BTreeSet::new();
        let mut left = vec![first];
        while let Some(pair) = left.pop() {
            if !seen.insert(pair) {
                continue;
            }
            self.budget.charge(STEP_MEMORY)?;

            let (was, now) = pair;
            let (old, new) = (&self.old[was], &self.new[now]);
            if old.form != new.form || old.variants.len() != new.variants.len() {
                return Ok(Some(why.to_owned()));
            }
            let is_same = match old.form {
                Form::Bytes(_) => old.label == new.label,
                Form::Handwritten => self.names.is_same(old.label, new.label),
                Form::Enum => old.label == new.label || self.can_be(pair),
                Form::Struct
                | Form::Number(_)
                | Form::Text
                | Form::Boxed
                | Form::Array(_)
                | Form::List
                | Form::Set
                | Form::Map
                | Form::Secret => true,
            };
            if !is_same {
                return Ok(Some(why.to_owned()));
            }
            if new.max < old.max {
                self.shorter(&outside.path, new);
            }

            let places = self.variant_places(Some(now), old, new)?;
            if !in_order(&places) {
                let names = old.variants.iter().map(|variant| variant.name);
                return Ok(Some(renamed(why, names, &places)));
            }
            for (tag, (before, after)) in old.variants.iter().zip(&new.variants).enumerate() {
                if before.parts.len() != after.parts.len() {
                    return Ok(Some(why.to_owned()));
                }

                let places = self.places(Some(now), before, after, tag)?;
                if old.form == Form::Struct
                    && !self.is_same_struct(pair, is_outermost(outside) && pair == first, &places)
                {
                    let name = not_the_same(old, new);
                    return Ok(Some(format!("{why}. In there {name}")));
                }
                if !in_order(&places) {
                    let names = before.parts.iter().map(|part| part.name);
                    return Ok(Some(renamed(why, names, &places)));
                }

                let parts = before.parts.iter().zip(&after.parts);
                left.extend(parts.map(|(old, new)| (old.node, new.node)));
            }
        }
        Ok(None)
    }

    fn link(&mut self, before: Option<usize>, name: Option<PakField>) -> Option<usize> {
        let Some(name) = name else {
            return before;
        };
        self.links.push(Link { before, name });
        Some(self.links.len() - 1)
    }

    fn change(&mut self, path: &str, is_new: bool) -> Result<usize, PakError> {
        self.budget.charge(size_of::<Change>() + path.len())?;
        self.plan.changes.push(Change {
            path: path.to_owned(),
            is_new,
        });
        Ok(self.plan.changes.len() - 1)
    }

    /// One that a default can take the place of.
    fn problem(&mut self, pair: &Pair, path: &str, why: String) -> Result<Step, PakError> {
        let why = self.problem_at(pair.link, path, why, pair.in_key)?;
        let skip = match pair.in_key {
            true => None,
            false => Some(self.step(pair.old, None, false, path.to_owned(), None)?),
        };
        Ok(Step::Problem { why, skip })
    }

    fn hopeless(&mut self, pair: &Pair, path: &str, why: String) -> Result<Step, PakError> {
        let why = self.problem_at(pair.link, path, why, true)?;
        Ok(Step::Problem { why, skip: None })
    }

    fn problem_at(
        &mut self,
        link: Option<usize>,
        path: &str,
        why: String,
        hopeless: bool,
    ) -> Result<usize, PakError> {
        let mut fields = Vec::new();
        let mut next = link;
        while let Some(link) = next {
            fields.push(self.links[link].name);
            next = self.links[link].before;
        }
        fields.reverse();
        let memory = size_of::<Problem>() + path.len() * 2 + why.len();
        self.budget
            .charge(memory + fields.len() * size_of::<PakField>())?;

        self.plan.problems.push(Problem {
            field: path.to_owned(),
            why,
            path: fields,
            holder: None,
            nameless: false,
            hopeless,
            max: None,
        });
        Ok(self.plan.problems.len() - 1)
    }

    /// Something handwritten that's gone can still be somewhere else in the new type.
    fn skip(&self, pair: &Pair) -> Option<Skip> {
        if let Some(new) = pair.new {
            return self.types.hooks[new].map(|hook| hook.skip);
        }

        self.names.skip(self.old[pair.old].label)
    }

    /// What's in a list, an array or a map.
    fn items(
        &mut self,
        pair: &Pair,
        path: &str,
        old: &Node<'_>,
        new: &Node<'_>,
    ) -> Result<Vec<usize>, PakError> {
        let mut items = Vec::new();
        for (part, new) in old.parts().iter().zip(new.parts()) {
            let to = pair.new.map(|_| new.node);
            let path = join(pair, path, part.name);
            let (name, is_key) = match (old.form, items.len()) {
                (Form::Map, 0) => (Some("key"), true),
                (Form::Map, _) => (Some("value"), false),
                (Form::Set, _) => (None, true),
                _ => (None, false),
            };
            let link = self.link(pair.link, name.map(|name| PakField { ty: "map", name }));
            let in_key = to.is_some() && (pair.in_key || is_key);
            items.push(self.step(part.node, to, in_key, path, link)?);
        }
        Ok(items)
    }

    fn variants(
        &mut self,
        pair: &Pair,
        path: &str,
        old: &Node<'_>,
        new: &Node<'_>,
    ) -> Result<Cases, PakError> {
        let work = old.variants.len().saturating_mul(new.variants.len());
        self.budget.charge(work)?;

        let hook = pair.new.and_then(|new| self.types.hooks[new]);
        let hook =
            hook.filter(|hook| !pair.in_key && self.has_default(hook, Defaults::WHOLE, path));
        let default = match hook {
            Some(hook) => Some((hook, self.change(path, true)?)),
            None => None,
        };

        let tags = self.variant_places(pair.new, old, new)?;
        let more = (0..new.variants.len()).any(|index| !tags.contains(&Some(index)));
        let mut all = Vec::new();
        for (index, (variant, tag)) in old.variants.iter().zip(tags).enumerate() {
            // What's in an Option or a Result has no name of its own, so the path goes on without it.
            let path = match variant.parts.as_slice() {
                [part] if part.name.is_empty() => path.to_owned(),
                _ => {
                    let name = tag.map_or(variant.name, |tag| new.variants[tag].name);
                    format!("{path}::{name}")
                }
            };
            let change = match default {
                Some(_) => Some(self.change(&path, false)?),
                None => None,
            };
            let places = match tag {
                Some(tag) => self.places(pair.new, variant, &new.variants[tag], tag)?,
                None => Vec::new(),
            };
            let why = match tag {
                Some(tag) => mixed_up(&variant.parts, &new.variants[tag].parts, &places),
                None if more => Some(format!(
                    "there's one in here and the variant is gone. If it has another name now, put `#[pak(was = \"{}\")]` on it",
                    variant.name
                )),
                None => Some("there's one in here and the variant is gone".to_owned()),
            };
            if let (Some(tag), None) = (tag, &why) {
                let both = (variant, &new.variants[tag]);
                all.push(Case {
                    fields: self.fields(pair, &path, both, tag, &places)?,
                    gone: None,
                    change,
                });
                continue;
            }

            let why = why.unwrap_or_default();
            let gone = self.problem_at(pair.link, &path, why, pair.in_key)?;
            self.plan.problems[gone].nameless = true;
            self.plan.problems[gone].holder = Some(path.clone());
            let skipped = Pair {
                new: None,
                in_key: false,
                path: path.clone(),
                ..*pair
            };
            let places: Vec<_> = (0..variant.parts.len()).map(Some).collect();
            all.push(Case {
                fields: self.fields(&skipped, &path, (variant, variant), index, &places)?,
                gone: Some(gone),
                change,
            });
        }
        Ok(Cases { all, default, more })
    }

    fn fields(
        &mut self,
        pair: &Pair,
        path: &str,
        (old, new): (&Variant<'_>, &Variant<'_>),
        tag: usize,
        places: &[Option<usize>],
    ) -> Result<Fields, PakError> {
        let hook = pair.new.and_then(|new| self.types.hooks[new]);
        // What's in an Option has no name, and its columns are those of the type in there.
        let hook = hook.filter(|_| new.parts.iter().all(|part| !part.name.is_empty()));
        let mut fields = Fields {
            tag,
            old: Vec::new(),
            new: Vec::new(),
            same: old.parts.len() == new.parts.len(),
            missing: Vec::new(),
            hook,
        };
        for (index, (part, &place)) in old.parts.iter().zip(places).enumerate() {
            fields.same &= place == Some(index);

            let to = place.filter(|_| pair.new.is_some());
            let to = to.map(|place| new.parts[place].node);
            let name = place.map_or(part.name, |place| new.parts[place].name);
            let path = join(pair, path, name);
            let change = match place {
                None => Some(self.change(&path, false)?),
                Some(place)
                    if !pair.in_key
                        && hook
                            .is_some_and(|hook| self.has_default(&hook, (tag, place), &path)) =>
                {
                    let gone = self.change(&path, false)?;
                    self.change(&path, true)?;
                    Some(gone)
                }
                Some(_) => None,
            };

            let name = hook
                .zip(place)
                .and_then(|(hook, place)| hook.name(tag, place));
            let link = self.link(pair.link, name);
            let in_key = pair.in_key && to.is_some();
            fields.old.push(Field {
                step: self.step(part.node, to, in_key, path, link)?,
                place,
                change,
                is_option: options(self.old, &self.old[part.node]) > 0,
            });
        }

        let gone = old.parts.iter().zip(&fields.old);
        let gone = gone.filter(|(_, field)| field.place.is_none());
        let gone: Vec<_> = gone.map(|(part, _)| part.name).collect();
        let gone = match gone.as_slice() {
            [] => None,
            [one] => Some(format!(
                "{one} is gone. If that's the same one with another name, put `#[pak(was = \"{one}\")]` on it"
            )),
            few if few.len() < 5 => Some(format!(
                "{} are gone. If it's one of those, say which with `#[pak(was = \"{}\")]`",
                few.join(" and "),
                few[0]
            )),
            many => Some(format!(
                "{} fields are gone. If it's one of those, say which with `#[pak(was = \"{}\")]`",
                many.len(),
                many[0]
            )),
        };

        for (index, part) in new.parts.iter().enumerate() {
            if fields.old.iter().any(|field| field.place == Some(index)) {
                continue;
            }

            let holder = path;
            let path = join(pair, path, part.name);
            let default = hook.map_or(Ok(false), |hook| self.default(&hook, (tag, index), &path));
            if default == Ok(true) {
                fields.new.push((index, self.change(&path, true)?));
                continue;
            }

            // A default you forgot shouldn't reset everything around it. A tuple has no place for one, so
            // that's a type that changed.
            if !hook.is_some_and(|hook| hook.is_derived()) {
                let why = format!(
                    "its {} is new, and only your own struct can have a default for that",
                    part.name
                );
                let problem = self.problem_at(pair.link, holder, why, pair.in_key)?;
                fields.missing.push((None, problem));
                continue;
            }

            let link = self.link(pair.link, hook.and_then(|hook| hook.name(tag, index)));
            let what_now = match (default, &gone) {
                (Err(why), _) => format!("and its default can't be sent, {why}"),
                (Ok(_), None) if part.is_place() => {
                    "and new ones go at the end here, with a `#[pak(default)]`".to_owned()
                }
                (Ok(_), None) => "so give it a `#[pak(default)]`".to_owned(),
                (Ok(_), Some(gone)) => {
                    format!("and {gone}. If it isn't, give it a `#[pak(default)]`")
                }
            };
            let why = format!("it's new, {what_now}");
            let problem = self.problem_at(link, &path, why, true)?;
            let its = format!("{holder}, its {} is new, {what_now}", part.name);
            self.budget.charge(its.len())?;
            self.plan.problems[problem].holder = Some(its);
            fields.missing.push((Some(index), problem));
        }
        Ok(fields)
    }
}

fn is_outermost(pair: &Pair) -> bool {
    pair.old == 0 && pair.new == Some(0)
}

fn in_order(places: &[Option<usize>]) -> bool {
    let mut places = places.iter().enumerate();
    places.all(|(index, place)| *place == Some(index))
}

/// Without names only the place says which field is which. With one less or one in the middle, every field
/// after it could be another one now and nobody can tell. A skipped one still has its place.
fn mixed_up(old: &[Part<'_>], new: &[Part<'_>], places: &[Option<usize>]) -> Option<String> {
    let has_places = |parts: &[Part<'_>]| parts.iter().all(Part::is_place);
    if old.is_empty() || new.is_empty() && !has_places(old) {
        return None;
    }

    // Somebody said which one it was.
    let has_name = |(old, place): (&Part<'_>, &Option<usize>)| {
        place.is_some_and(|place| old.is_place() != new[place].is_place())
    };
    if old.iter().zip(places).any(has_name) {
        return None;
    }

    match (has_places(old), has_places(new)) {
        (true, _) if new.is_empty() => Some("it had fields and now it has none".to_owned()),
        (true, true) => {
            let place = |part: &Part<'_>| part.name.parse::<usize>().unwrap_or(usize::MAX);
            let end = |parts: &[Part<'_>]| parts.iter().map(place).max();
            let is_in = |parts: &[Part<'_>], part: &Part<'_>| {
                parts.iter().any(|other| other.name == part.name)
            };
            let added: Vec<_> = new.iter().filter(|new| !is_in(old, new)).collect();
            let is_gone = old.iter().any(|old| !is_in(new, old));
            if end(old) > end(new) || is_gone && !added.is_empty() {
                let why = "one of its fields is gone, and without names it could be any of them";
                return Some(why.to_owned());
            }

            let is_mixed = added.into_iter().any(|new| Some(place(new)) < end(old));
            is_mixed.then(|| "it has a new field that isn't at the end, and without names it could be any of them".to_owned())
        }
        (true, false) => Some(format!(
            "its fields had no names and now they do. Say which one it was with `#[pak(was = \"{}\")]`, that's the first",
            old[0].name
        )),
        (false, true) => Some(format!(
            "its fields had names and now they don't. Say which one it was with `#[pak(was = \"{}\")]`",
            old[0].name
        )),
        (false, false) => None,
    }
}

/// The handwritten types by what's left of their name after a move, in the order of [`MOVED`].
struct Names<'p> {
    old: [BTreeMap<String, BTreeSet<&'p str>>; 2],
    /// Nobody looks into a secret, so for one that's only in there it's `None`.
    new: [BTreeMap<String, BTreeMap<&'p str, Option<Skip>>>; 2],
}
impl<'p> Names<'p> {
    fn new(old: &'p [Node<'p>], new: &'p [Node<'p>], hooks: &[Option<Hook>]) -> Self {
        let mut names = Self {
            old: MOVED.map(|_| BTreeMap::new()),
            new: MOVED.map(|_| BTreeMap::new()),
        };
        let is_handwritten = |node: &Node<'_>| node.form == Form::Handwritten;
        for node in old.iter().filter(|node| is_handwritten(node)) {
            for (short, old) in MOVED.iter().zip(&mut names.old) {
                let labels = old.entry(short(node.label)).or_default();
                labels.insert(node.label);
            }
        }
        for (node, hook) in new
            .iter()
            .zip(hooks)
            .filter(|(node, _)| is_handwritten(node))
        {
            for (short, new) in MOVED.iter().zip(&mut names.new) {
                let labels = new.entry(short(node.label)).or_default();
                let skip = labels.entry(node.label).or_default();
                *skip = skip.or(hook.map(|hook| hook.skip));
            }
        }
        names
    }

    /// Also when it moved, so it's the only one that had this name and isn't where it was.
    fn is_same(&self, old: &str, new: &str) -> bool {
        let moved = |(way, short): (usize, &fn(&str) -> String)| {
            let key = short(old);
            let was = self.old[way].get(&key).map_or(0, BTreeSet::len);
            let now = self.new[way].get(&key);
            key == short(new) && was == 1 && now.is_some_and(|now| !now.contains_key(old))
        };
        old == new || MOVED.iter().enumerate().any(moved)
    }

    /// Only with its whole path. The wrong one leaves some of the bytes for the next field, and nobody hears that.
    fn skip(&self, old: &str) -> Option<Skip> {
        let now = self.new[0].get(&MOVED[0](old))?;
        now.get(old).copied().flatten()
    }

    /// A few of the ones it could be, for the error.
    fn others(&self, old: &str) -> Vec<&'p str> {
        let key = MOVED[0](old);
        let was = self.old[0].get(&key).into_iter().flatten().copied();
        let now = self.new[0].get(&key).into_iter().flat_map(BTreeMap::keys);

        let mut others = Vec::new();
        for label in was.chain(now.copied()) {
            if label != old && !others.contains(&label) {
                others.push(label);
            }
            // The old ones can be from a stranger who has a million of them.
            if others.len() == 3 {
                break;
            }
        }
        others
    }
}

/// One of these isn't there anymore, or they only moved.
fn renamed<'n>(
    why: &str,
    mut names: impl Iterator<Item = &'n str>,
    places: &[Option<usize>],
) -> String {
    let gone = places.iter().position(Option::is_none);
    match gone.and_then(|gone| names.nth(gone)) {
        Some(name) => format!(
            "{why}, and {name} is gone. If it only has another name, put `#[pak(was = \"{name}\")]` on it"
        ),
        None => why.to_owned(),
    }
}

fn not_the_same(old: &Node<'_>, new: &Node<'_>) -> String {
    let changed = format!("this was {} and now it's {}", old.what(), new.what());
    let are_yours = old.is_yours() && new.is_yours() && old.form == new.form;
    if are_yours && (old.of() == new.of() || old.of().is_empty()) {
        return format!(
            "{changed}. If that's only a new name, put `#[pak(was = \"{}\")]` on it",
            old.name()
        );
    }

    // Nobody can say `was` on the `Channel` in an `Id<Channel>` or on a handwritten type, so the shape has to.
    let version = |node: &Node<'_>| node.label.rsplit(' ').next().map(ToOwned::to_owned);
    let is_only = match (old.form, new.form) {
        (Form::Handwritten, Form::Handwritten) => version(old) == version(new),
        _ => {
            let is_one = |node: &Node<'_>| node.is_yours() || node.name() == "PhantomData";
            is_one(old) && is_one(new) && old.form == new.form && old.of() != new.of()
        }
    };
    if !is_only {
        return changed;
    }

    // An `Id<Channel>` can also be the end of a `MyId<Channel>`.
    let label = |node: &Node<'_>| match node.label.split_once(" VERSION = ") {
        Some((name, _)) => format!("{name} VERSION"),
        None => node.label.to_owned(),
    };
    format!(
        "{changed}. If that's only a new name, put it in the shape with `shape.replace(\"{}\", \"{}\")`",
        label(old),
        label(new)
    )
}

/// A list or an array of these is bits.
fn has_bools(nodes: &[Node<'_>], node: &Node<'_>) -> bool {
    match (node.form, node.parts()) {
        (Form::List | Form::Array(_), [item]) => match nodes[item.node].form {
            Form::Number(number) => number.what == What::Bool,
            _ => false,
        },
        _ => false,
    }
}

/// How many Options there are around it, a Box in between doesn't change what a None means.
fn options<'n, 't>(nodes: &'n [Node<'t>], mut node: &'n Node<'t>) -> usize {
    let mut count = 0;
    loop {
        let item = match node.form {
            Form::Boxed => &node.variants[0].parts[0],
            Form::Enum if node.is_option() => {
                count += 1;
                &node.variants[1].parts[0]
            }
            _ => return count,
        };
        node = &nodes[item.node];
    }
}

fn join(pair: &Pair, path: &str, name: &str) -> String {
    if pair.new.is_none() {
        return path.to_owned();
    }
    // A list isn't a name, so what's in it still gets to use its own.
    if name.is_empty() {
        return pair.path.clone();
    }
    format!("{path}.{name}")
}
