use super::{
    Bits, Limit, List, Pair, Place, Planner, STEP_MEMORY, Step, join,
    names::{in_order, mixed_up, new_name, renamed},
    problems::{Fix, When},
};
use crate::{
    Kind, PakError, PakField,
    old_shape::shape::{Form, Node, What},
};
use alloc::{borrow::ToOwned, collections::BTreeSet, format, string::String, vec, vec::Vec};

impl<'p> Planner<'p> {
    pub fn compare(&mut self, pair: &Pair) -> Result<Step, PakError> {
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
        let limit = match new.max < old.max && old.form == new.form && new.has_length() {
            true => {
                let path = if path.is_empty() { new.label } else { path };
                let why = self.problem_at(pair.place.link, path, String::new(), Fix::Said)?;
                self.plan.problems[why].when = When::Longer(new.max);
                Some(Limit { max: new.max, why })
            }
            false => None,
        };

        let step = match (old.form, new.form) {
            (Form::Number(old), Form::Number(new)) if old.fits(new) => Step::Number(old, new),
            (Form::Text, Form::Text) => Step::Text {
                limit,
                inline: new.is_inline() && old.label != new.label,
            },
            (Form::Bytes(count), Form::Bytes(_)) if old.label == new.label => Step::Bytes(count),
            (Form::Struct, Form::Struct)
                if !new.is_named() && old.parts().len() != new.parts().len() =>
            {
                self.changed(pair, "")?
            }
            (Form::Struct, Form::Struct) => {
                let (before, now) = (&old.variants[0], &new.variants[0]);
                let places = self.places(pair.new, before, now, 0)?;
                let is_same = pair.new.is_none_or(|new| {
                    self.is_same_struct((pair.old, new), is_outermost(pair), &places)
                });
                if !is_same {
                    self.changed(pair, &new_name(old, new))?
                } else if let Some(mixed) = mixed_up(&before.parts, &now.parts, &places) {
                    let why = self.mixed(pair, path, mixed)?;
                    self.problem(pair, path, why)?
                } else {
                    Step::Struct(self.fields(pair, path, (before, now), 0, &places)?)
                }
            }
            (Form::Enum, Form::Enum)
                if pair.new.is_some()
                    && old.is_option()
                    && options(self.old, old) < options(self.new, new) =>
            {
                self.changed(pair, ", so a None could be either of them")?
            }
            (Form::Enum, Form::Enum)
                if old.label == new.label
                    || pair.new.is_some_and(|new| self.can_be((pair.old, new))) =>
            {
                self.variants(pair, path, old, new)?
            }
            // A `Box<Option<T>>` that's an `Option<T>` now only loses its Box.
            (_, Form::Enum)
                if new.is_option() && (old.form != Form::Boxed || options(self.old, old) == 0) =>
            {
                let item = Some(new.variants[1].parts[0].node);
                Step::Wrapped {
                    item: self.inner(pair, pair.old, item)?,
                    some: true,
                    grows: 0,
                }
            }
            (Form::Boxed, Form::Boxed) => Step::Boxed {
                old: pair.old,
                item: self.single_item(pair, old, new)?,
                grows: Some(self.row(pair)),
            },
            (_, Form::Boxed) => {
                let item = Some(new.parts()[0].node);
                Step::Wrapped {
                    item: self.inner(pair, pair.old, item)?,
                    some: false,
                    grows: self.row(pair),
                }
            }
            (Form::Boxed, _) => {
                let old = old.parts()[0].node;
                Step::Boxed {
                    old: pair.old,
                    item: self.inner(pair, old, pair.new)?,
                    grows: None,
                }
            }
            (Form::Array(count), Form::Array(other)) if count == other => Step::Array {
                count,
                bits: self.bits(pair),
                item: self.single_item(pair, old, new)?,
                list: None,
            },
            (Form::Array(count), Form::List) if count <= new.max => Step::Array {
                count,
                bits: self.bits(pair),
                item: self.single_item(pair, old, new)?,
                list: Some(self.row(pair)),
            },
            (Form::Array(_), Form::List) => {
                self.changed(pair, &format!(", and only {} fit in there", new.max))?
            }
            (Form::List, Form::List) | (Form::Set, Form::Set) | (Form::Map, Form::Map) => {
                Step::List(List {
                    old: pair.old,
                    bits: self.bits(pair),
                    items: self.items(pair, path, old, new)?,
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
                    Some(why) => {
                        let fix = self.owners[pair.place.owner].fix;
                        let why = self.problem_at(pair.place.link, path, why, fix)?;
                        self.problem(pair, path, why)?
                    }
                    None => Step::Secret {
                        value: old.parts()[0].node,
                        keep: pair.new.is_some(),
                        limit,
                    },
                }
            }
            (_, Form::Secret) => {
                let item = Some(new.parts()[0].node);
                Step::Hidden(self.inner(pair, pair.old, item)?)
            }
            (Form::Handwritten, Form::Handwritten) if self.names.is_same(old.label, new.label) => {
                Step::Handwritten {
                    keep: pair.new.is_some(),
                }
            }
            _ => self.changed(pair, &new_name(old, new))?,
        };
        self.plan.same_bytes &= pair.new.is_some() && has_same_bytes(&step, old, new);
        Ok(step)
    }

    fn inner(&mut self, pair: &Pair, old: usize, new: Option<usize>) -> Result<usize, PakError> {
        self.step((old, new, pair.in_key), pair.path.clone(), pair.place)
    }

    fn single_item(
        &mut self,
        pair: &Pair,
        old: &Node<'_>,
        new: &Node<'_>,
    ) -> Result<usize, PakError> {
        let to = pair.new.map(|_| new.parts()[0].node);
        self.inner(pair, old.parts()[0].node, to)
    }

    fn bits(&self, pair: &Pair) -> Bits {
        let from = has_bools(self.old, &self.old[pair.old]);
        let to = pair
            .new
            .map_or(from, |new| has_bools(self.new, &self.new[new]));
        match (from, to) {
            (false, false) => Bits::Plain,
            (true, true) => Bits::Packed,
            (true, false) => Bits::Split,
            (false, true) => Bits::Join,
        }
    }

    fn row(&self, pair: &Pair) -> usize {
        let hook = pair.new.and_then(|new| self.types.hooks[new]);
        hook.map_or(0, |hook| hook.row())
    }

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
            let link = self.link(
                pair.place.link,
                name.map(|name| PakField { ty: "map", name }),
                0,
            );
            let in_key = to.is_some() && (pair.in_key || is_key);
            let place = Place { link, ..pair.place };
            items.push(self.step((part.node, to, in_key), path, place)?);
        }
        Ok(items)
    }

    fn changed_in_secret(
        &mut self,
        outside: &Pair,
        old: &Node<'p>,
        new: &Node<'p>,
    ) -> Result<Option<String>, PakError> {
        let why = "is a secret and your type has something else in it, so nobody can read it";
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
                // Eight bools share a byte, and ones that are sent `as` a bool don't.
                Form::Array(_) | Form::List => has_bools(self.old, old) == has_bools(self.new, new),
                Form::Struct
                | Form::Number(_)
                | Form::Text
                | Form::Boxed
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
                    let name = new_name(old, new);
                    let (old, new) = (old.name(), new.name());
                    return Ok(Some(format!(
                        "{why}. In there {old} is saved and your type wants {new}{name}"
                    )));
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

    fn shorter(&mut self, path: &str, new: &Node<'_>) {
        let path = if path.is_empty() { new.label } else { path };
        self.plan.shorter.push((path.to_owned(), new.max));
        self.plan.same_bytes = false;
    }
}

fn has_same_bytes(step: &Step, old: &Node<'_>, new: &Node<'_>) -> bool {
    let is_same = match step {
        Step::Number(old, new) => (old.what, old.bits) == (new.what, new.bits),
        Step::Text { limit, .. } => limit.is_none(),
        Step::Struct(fields) => fields.same,
        Step::Enum(cases) => {
            let mut all = cases.all.iter().enumerate();
            let tags = [old, new].map(|node| Kind::tag(node.variants.len()).bytes);
            tags[0] == tags[1]
                && all.all(|(tag, case)| {
                    let is_there = case.gone.is_none() && case.change.is_none();
                    is_there && case.fields.tag == tag && case.fields.same
                })
        }
        Step::Boxed { grows, .. } => grows.is_some(),
        Step::Array { bits, list, .. } => {
            // A `[u8; 5]` goes in words and a `[NonZeroU8; 5]` doesn't.
            let has_same_columns = (old.columns, old.flat) == (new.columns, new.flat);
            bits.unchanged() && list.is_none() && has_same_columns
        }
        Step::List(list) => list.limit.is_none() && list.bits.unchanged(),
        Step::Secret { keep, limit, .. } => *keep && limit.is_none(),
        Step::Handwritten { keep } => *keep,
        Step::Bytes(_) => true,
        Step::Wrapped { .. }
        | Step::Hidden(_)
        | Step::Nothing
        | Step::Problem { .. }
        | Step::Never => false,
    };
    is_same && old.is_alias == new.is_alias
}

fn is_outermost(pair: &Pair) -> bool {
    pair.old == 0 && pair.new == Some(0)
}

fn has_bools(nodes: &[Node<'_>], node: &Node<'_>) -> bool {
    match (node.form, node.parts()) {
        (Form::List | Form::Array(_), [item]) => match nodes[item.node].form {
            Form::Number(number) => number.what == What::Bool && !nodes[item.node].is_alias,
            _ => false,
        },
        _ => false,
    }
}

pub fn options<'n, 't>(nodes: &'n [Node<'t>], mut node: &'n Node<'t>) -> usize {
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
