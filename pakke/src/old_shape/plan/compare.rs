use super::{
    Bits, Limit, List, Pair, Place, Planner, STEP_MEMORY, Step, join,
    names::{in_order, mixed_up, renamed, type_rename_hint},
    problems::{Fix, When},
};
use crate::{
    Kind, PakError, PakField,
    old_shape::shape::{Form, Node, What, written},
};
use alloc::{borrow::ToOwned, collections::BTreeSet, format, string::String, vec, vec::Vec};

const CHANGED_MESSAGE: &str =
    "has changed inside `PakBytes`. Pakke can't convert the packed message";

impl<'p> Planner<'p> {
    pub fn compare(&mut self, pair: &Pair) -> Result<Step, PakError> {
        let old = &self.old[pair.old];
        let new = match pair.new {
            Some(new) => &self.new[new],
            None => old,
        };
        if pair.new.is_none() && old.columns == Some(0) {
            return Ok(Step::Nothing);
        }

        let path = match (pair.path.as_str(), new.form) {
            ("", Form::Struct | Form::Enum) => new.name(),
            ("", Form::Map) => "map",
            (path, _) => path,
        };
        let limit = self.stricter_limit(pair.place.link, path, old, new)?;

        let step = match (old.form, new.form) {
            (Form::Number(old), Form::Number(new)) if old.fits(new) => Step::Number(old, new),
            (Form::Text, Form::Text) => Step::Text {
                limit,
                inline: new.is_inline() && old.label != new.label,
            },
            (Form::Bytes(count), Form::Bytes(_)) if old.label == new.label => Step::Bytes(count),
            (Form::Struct, Form::Struct) if old.can_name_tuple(new) => self.changed(
                pair,
                ". A bare tuple can't say which saved field goes where",
            )?,
            (Form::Struct, Form::Struct)
                if !new.is_named() && old.parts().len() != new.parts().len() =>
            {
                self.changed(pair, "")?
            }
            (Form::Struct, Form::Struct) => {
                let (before, now) = (&old.variants[0], &new.variants[0]);
                let places = self.places(pair.new, before, now, 0)?;
                let is_same = pair
                    .new
                    .is_none_or(|new| self.is_same_struct((pair.old, new), is_root(pair), &places));
                if !is_same {
                    self.changed(pair, &type_rename_hint(old, new))?
                } else if new.can_name_tuple(old)
                    && let Some(missing) = places.iter().position(Option::is_none)
                {
                    let tuple = written(self.old, pair.old);
                    let place = before.parts[missing].name;
                    let reason = format!(
                        "is saved as the tuple {tuple}. Put `#[pak(was = \"{place}\")]` on the field that gets `.{place}` and do the same for each tuple position"
                    );
                    let problem = self.problem_at(pair.place.link, path, reason, Fix::NoHint)?;
                    self.problem(pair, path, problem)?
                } else if let Some(mixed) = mixed_up(&before.parts, &now.parts, &places) {
                    let problem = self.mixed(pair, path, mixed)?;
                    self.problem(pair, path, problem)?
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
                    || pair.new.is_some_and(|new| self.can_rename((pair.old, new))) =>
            {
                self.variants(pair, path, old, new)?
            }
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
            (Form::Array(_), Form::List) if new.message.is_some() => self.changed(pair, "")?,
            (Form::Array(count), Form::List) if count <= new.max_len => Step::Array {
                count,
                bits: self.bits(pair),
                item: self.single_item(pair, old, new)?,
                list: Some(self.row(pair)),
            },
            (Form::Array(_), Form::List) => {
                self.changed(pair, &format!(", and only {} fit in there", new.max_len))?
            }
            (Form::List, Form::List) if old.message.is_some() != new.message.is_some() => {
                self.changed(pair, "")?
            }
            (Form::List, Form::List) if pair.new.is_some() && !self.same_message(old, new)? => {
                let fix = self.owners[pair.place.owner].fix;
                let problem =
                    self.problem_at(pair.place.link, path, CHANGED_MESSAGE.to_owned(), fix)?;
                self.problem(pair, path, problem)?
            }
            (Form::List, Form::List) | (Form::Set, Form::Set) | (Form::Map, Form::Map) => {
                Step::List(List {
                    old: pair.old,
                    bits: self.bits(pair),
                    items: self.items(pair, path, old, new)?,
                    limit,
                    inline: new.is_inline() && old.label != new.label,
                    collision: None,
                    grows: self.row(pair),
                })
            }
            (Form::Secret, Form::Secret) => {
                let comparison = match pair.new {
                    Some(_) => self.compare_secret(pair, old, new)?,
                    None => Ok(Vec::new()),
                };
                match comparison {
                    Err(reason) => {
                        let fix = self.owners[pair.place.owner].fix;
                        let problem = self.problem_at(pair.place.link, path, reason, fix)?;
                        self.problem(pair, path, problem)?
                    }
                    Ok(limit_problems) => Step::Secret {
                        keep: pair.new.is_some(),
                        limit_problems,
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
            _ => self.changed(pair, &type_rename_hint(old, new))?,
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
        let from = packs_bools(self.old, &self.old[pair.old]);
        let to = pair
            .new
            .map_or(from, |new| packs_bools(self.new, &self.new[new]));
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

    fn same_message(&self, old: &Node<'_>, new: &Node<'_>) -> Result<bool, PakError> {
        let first = match (old.message, new.message) {
            (None, None) => return Ok(true),
            (Some(was), Some(now)) => (was, now),
            _ => return Ok(false),
        };

        let mut seen = BTreeSet::new();
        let mut pending = vec![first];
        while let Some((was, now)) = pending.pop() {
            if !seen.insert((was, now)) {
                continue;
            }
            self.budget.charge(STEP_MEMORY)?;

            let (old, new) = (&self.old[was], &self.new[now]);
            if old.label != new.label
                || old.is_alias != new.is_alias
                || old.max_len > new.max_len
                || old.max_items > new.max_items
                || old.variants.len() != new.variants.len()
            {
                return Ok(false);
            }
            pending.extend(old.message.zip(new.message));

            for (before, after) in old.variants.iter().zip(&new.variants) {
                if before.name != after.name || before.parts.len() != after.parts.len() {
                    return Ok(false);
                }
                for (left, right) in before.parts.iter().zip(&after.parts) {
                    if left.name != right.name {
                        return Ok(false);
                    }
                    pending.push((left.node, right.node));
                }
            }
        }
        Ok(true)
    }

    fn compare_secret(
        &mut self,
        outside: &Pair,
        old: &Node<'p>,
        new: &Node<'p>,
    ) -> Result<Result<Vec<usize>, String>, PakError> {
        let reason = "is a secret and your type has something else in it, so nobody can read it";
        let first = (old.parts()[0].node, new.parts()[0].node);
        let mut limit_problems = Vec::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![first];
        while let Some(pair) = pending.pop() {
            if !seen.insert(pair) {
                continue;
            }
            self.budget.charge(STEP_MEMORY)?;

            let (was, now) = pair;
            let (old, new) = (&self.old[was], &self.new[now]);
            if old.form != new.form || old.variants.len() != new.variants.len() {
                return Ok(Err(reason.to_owned()));
            }
            if !self.same_message(old, new)? {
                return Ok(Err(CHANGED_MESSAGE.to_owned()));
            }
            let is_same = match old.form {
                Form::Bytes(_) => old.label == new.label,
                Form::Handwritten => self.names.is_same(old.label, new.label),
                Form::Enum => old.label == new.label || self.can_rename(pair),
                Form::Array(_) | Form::List => {
                    packs_bools(self.old, old) == packs_bools(self.new, new)
                }
                Form::Struct
                | Form::Number(_)
                | Form::Text
                | Form::Boxed
                | Form::Set
                | Form::Map
                | Form::Secret => true,
            };
            if !is_same {
                return Ok(Err(reason.to_owned()));
            }
            let limit = self.stricter_limit(outside.place.link, &outside.path, old, new)?;
            limit_problems.extend(limit.map(|limit| limit.problem));

            let places = self.variant_places(Some(now), old, new)?;
            if !in_order(&places) {
                let names = old.variants.iter().map(|variant| variant.name);
                return Ok(Err(renamed(reason, names, &places)));
            }
            for (tag, (before, after)) in old.variants.iter().zip(&new.variants).enumerate() {
                if before.parts.len() != after.parts.len() {
                    return Ok(Err(reason.to_owned()));
                }

                let places = self.places(Some(now), before, after, tag)?;
                if old.form == Form::Struct
                    && !self.is_same_struct(pair, is_root(outside) && pair == first, &places)
                {
                    let name = type_rename_hint(old, new);
                    let (old, new) = (old.name(), new.name());
                    return Ok(Err(format!(
                        "{reason}. In there {old} is saved and your type wants {new}{name}"
                    )));
                }
                if !in_order(&places) {
                    let names = before.parts.iter().map(|part| part.name);
                    return Ok(Err(renamed(reason, names, &places)));
                }

                let parts = before.parts.iter().zip(&after.parts);
                pending.extend(parts.map(|(old, new)| (old.node, new.node)));
            }
        }
        Ok(Ok(limit_problems))
    }

    fn stricter_limit(
        &mut self,
        link: Option<usize>,
        path: &str,
        old: &Node<'_>,
        new: &Node<'_>,
    ) -> Result<Option<Limit>, PakError> {
        if new.max_len >= old.max_len || old.form != new.form || !new.has_length() {
            return Ok(None);
        }

        let path = if path.is_empty() { new.label } else { path };
        let problem = self.problem_at(link, path, String::new(), Fix::NoHint)?;
        self.plan.problems[problem].when = When::Longer(new.max_len);
        Ok(Some(Limit {
            max: new.max_len,
            problem,
        }))
    }
}

fn has_same_bytes(step: &Step, old: &Node<'_>, new: &Node<'_>) -> bool {
    let is_same = match step {
        Step::Number(old, new) => (old.what, old.bits) == (new.what, new.bits),
        Step::Text { limit, .. } => limit.is_none(),
        Step::Struct(fields) => fields.same,
        Step::Enum(cases) => {
            let [old, new] = [old, new].map(|node| Kind::tag(node.variants.len()).bytes);
            old == new
                && cases.all.iter().enumerate().all(|(tag, case)| {
                    case.problem.is_none()
                        && case.change.is_none()
                        && case.fields.tag == tag
                        && case.fields.same
                })
        }
        Step::Boxed { grows, .. } => grows.is_some(),
        Step::Array { bits, list, .. } => {
            let has_same_columns = (old.columns, old.flat) == (new.columns, new.flat);
            bits.unchanged() && list.is_none() && has_same_columns
        }
        Step::List(list) => list.limit.is_none() && list.bits.unchanged(),
        Step::Secret {
            keep,
            limit_problems,
        } => *keep && limit_problems.is_empty(),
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

fn is_root(pair: &Pair) -> bool {
    pair.old == 0 && pair.new == Some(0)
}

fn packs_bools(nodes: &[Node<'_>], node: &Node<'_>) -> bool {
    let (Form::List | Form::Array(_), [item]) = (node.form, node.parts()) else {
        return false;
    };
    let item = &nodes[item.node];
    matches!(item.form, Form::Number(number) if number.what == What::Bool) && !item.is_alias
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
