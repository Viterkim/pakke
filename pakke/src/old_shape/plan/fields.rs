#[cfg(feature = "std")]
use super::Rename;
use super::{
    Case, Cases, Field, Fields, Hook, Owner, Pair, Place, Planner, Step,
    compare::options,
    hooks::DefaultCheck,
    join,
    names::{mixed_up, unmatched},
    problems::{Fix, When},
};
use crate::{
    Defaults, PakChange, PakChangeKind, PakError, PakPath,
    old_shape::shape::{Form, Node, Part, Variant},
};
use alloc::{borrow::ToOwned, format, string::String, vec::Vec};

impl Planner<'_> {
    pub fn variants(
        &mut self,
        pair: &Pair,
        path: &str,
        old: &Node<'_>,
        new: &Node<'_>,
    ) -> Result<Step, PakError> {
        self.budget
            .charge(old.variants.len().saturating_mul(size_of::<Case>()))?;

        let hook = pair.new.and_then(|new| self.types.hooks[new]);
        let hook = hook.filter(|hook| {
            !pair.in_key
                && hook.defaulted.contains(&Defaults::WHOLE)
                && self.usable_default(hook, Defaults::WHOLE, path)
        });
        let tags = self.variant_places(pair.new, old, new)?;
        if hook.is_none()
            && let Some(first) = old.variants.first()
            && tags.iter().all(Option::is_none)
        {
            let mut reason = format!(
                "has none of the variants that are saved. If yours only have other names, put a `#[pak(was = \"{}\")]` on the one for {}, and the same for the others",
                first.name, first.name
            );
            if !pair.in_key {
                reason +=
                    ". For the enum's default in their place put `#[pak(default)]` on the enum";
            }
            let problem = self.problem_at(
                pair.place.link,
                path,
                reason,
                self.owners[pair.place.owner].fix,
            )?;
            return self.problem(pair, path, problem);
        }

        let has_new_variants = !unmatched(&tags, new.variants.len()).is_empty();
        let mut all = Vec::new();
        for (index, (variant, tag)) in old.variants.iter().zip(tags).enumerate() {
            let path = match variant.parts.as_slice() {
                [part] if part.name.is_empty() => path.to_owned(),
                _ => {
                    let name = tag.map_or(variant.name, |tag| new.variants[tag].name);
                    format!("{path}::{name}")
                }
            };

            let (problem, change) = match tag {
                Some(tag) => {
                    let now = &new.variants[tag];
                    let places = self.places(pair.new, variant, now, tag)?;
                    let Some(mixed) = mixed_up(&variant.parts, &now.parts, &places) else {
                        all.push(Case {
                            fields: self.fields(pair, &path, (variant, now), tag, &places)?,
                            problem: None,
                            change: None,
                        });
                        continue;
                    };
                    (Some(self.mixed(pair, &path, mixed)?), None)
                }
                None if hook.is_some() => (None, Some(self.change(&path, PakChangeKind::Unknown)?)),
                None => {
                    let mut hint = String::new();
                    if has_new_variants {
                        hint += &format!(
                            ". If yours has another name, put `#[pak(was = \"{}\")]` on it",
                            variant.name
                        );
                    }
                    hint += match (pair.in_key, self.owners[pair.place.owner].fix) {
                        (false, _) => {
                            ". For the enum's default in its place put `#[pak(default)]` on the enum"
                        }
                        (true, Fix::Whole) => "",
                        (true, _) => {
                            ". To throw all of it away put `#[pak(reset)]` on the field with the whole map or set"
                        }
                    };
                    let reason = format!("isn't in your type and there's one in here{hint}");
                    let problem = self.problem_at(pair.place.link, &path, reason, Fix::NoHint)?;
                    self.plan.problems[problem].when = When::Variant;
                    #[cfg(feature = "std")]
                    {
                        self.plan.problems[problem].hint = hint;
                    }
                    (Some(problem), None)
                }
            };

            let skipped = Pair {
                new: None,
                in_key: false,
                path,
                ..*pair
            };
            let places: Vec<_> = (0..variant.parts.len()).map(Some).collect();
            all.push(Case {
                fields: self.fields(&skipped, &skipped.path, (variant, variant), index, &places)?,
                problem,
                change,
            });
        }
        Ok(Step::Enum(Cases {
            all,
            default: hook,
            has_new_variants,
        }))
    }

    pub fn fields(
        &mut self,
        pair: &Pair,
        path: &str,
        (old, new): (&Variant<'_>, &Variant<'_>),
        tag: usize,
        places: &[Option<usize>],
    ) -> Result<Fields, PakError> {
        let hook = pair.new.and_then(|new| self.types.hooks[new]);
        // An `Option<T>` hook has the field names of `T`.
        let hook = hook.filter(|_| new.parts.iter().all(|part| !part.name.is_empty()));
        let holder = pair.new.map(|new| &self.new[new]);
        let holder = holder.filter(|holder| holder.is_derived());
        let mut fields = Fields {
            tag,
            old: Vec::new(),
            new: Vec::new(),
            same: old.parts.len() == new.parts.len(),
            missing: Vec::new(),
            hook,
        };

        let hook = hook.as_ref();
        let mut removed = Vec::new();
        for (index, (part, &place)) in old.parts.iter().zip(places).enumerate() {
            fields.same &= place == Some(index);

            let to = pair.new.and(place).map(|place| new.parts[place].node);
            let name = place.map_or(part.name, |place| new.parts[place].name);
            let path = join(pair, path, name);
            let target = hook.zip(place);
            let reset =
                target.filter(|(hook, place)| !pair.in_key && hook.resets.contains(&(tag, *place)));
            let change = match (place, reset) {
                (None, _) => {
                    let change = self.change(&path, PakChangeKind::Unknown)?;
                    removed.push((part, change));
                    Some(change)
                }
                (_, Some((hook, place))) if self.usable_default(hook, (tag, place), &path) => {
                    Some(self.change(&path, PakChangeKind::Reset)?)
                }
                _ => None,
            };

            let name = target.and_then(|(hook, place)| hook.name(tag, place));
            let link = self.link(pair.place.link, name, tag);
            let in_key = pair.in_key && to.is_some();
            let owner = match (holder, place.zip(to)) {
                (Some(holder), Some((place, to))) => {
                    self.budget.charge(size_of::<Owner>() + path.len())?;
                    self.owners.push(Owner {
                        path: path.clone(),
                        link,
                        old: part.node,
                        new: to,
                        fix: match self.owners[pair.place.owner].fix {
                            Fix::Whole if in_key => Fix::Whole,
                            _ if in_key => Fix::Key,
                            _ if reset.is_some() && change.is_none() => Fix::NoHint,
                            _ if !new.parts[place].is_positional() => Fix::Field,
                            _ if holder.form == Form::Enum => Fix::Variant,
                            _ => Fix::Place,
                        },
                    });
                    self.owners.len() - 1
                }
                _ => pair.place.owner,
            };
            let field_place = Place {
                link,
                owner,
                ..pair.place
            };
            fields.old.push(Field {
                step: self.step((part.node, to, in_key), path, field_place)?,
                place,
                change,
                is_option: options(self.old, &self.old[part.node]) > 0,
            });
        }

        let mut rename = None;
        for index in unmatched(places, new.parts.len()) {
            let part = &new.parts[index];
            let path = join(pair, path, part.name);
            let default = hook.filter(|hook| hook.defaulted.contains(&(tag, index)));
            let hint_text = match default.map(|hook| self.try_default(hook, (tag, index), &path)) {
                Some(Ok(())) => {
                    let change = self.change(&path, PakChangeKind::Missing)?;
                    fields.new.push((index, change));
                    continue;
                }
                Some(Err(reason)) => format!("and its default can't be sent, {reason}"),
                None if !removed.is_empty() => {
                    let hint = rename.get_or_insert_with(|| rename_hint(&removed));
                    format!("and {hint}. If it isn't, give it a `#[pak(default)]`")
                }
                None if part.is_positional() => {
                    "and new ones go at the end here, with a `#[pak(default)]`".to_owned()
                }
                None => "so give it a `#[pak(default)]`".to_owned(),
            };

            let link = self.link(
                pair.place.link,
                hook.and_then(|hook| hook.name(tag, index)),
                tag,
            );
            let reason = format!("isn't in what's saved, {hint_text}");
            // A missing default shouldn't reset the whole struct.
            fields
                .missing
                .push(self.unrecoverable(link, &path, reason)?);
        }

        #[cfg(feature = "std")]
        if let [(part, change)] = removed.as_slice()
            && let [(place, added)] = fields.new.as_slice()
            && fields.missing.is_empty()
        {
            self.plan.renames.push(Rename {
                removed: *change,
                new: *added,
                was: part.name.to_owned(),
                nodes: (part.node, new.parts[*place].node),
            });
        }
        Ok(fields)
    }

    fn try_default(
        &mut self,
        hook: &Hook,
        place: (usize, usize),
        path: &str,
    ) -> Result<(), String> {
        match (hook.check_default)(hook, place) {
            DefaultCheck::Valid => {}
            DefaultCheck::Refused(reason) => return Err(reason),
            DefaultCheck::Panicked => {
                let refused = format!(
                    "The default of {path} panics in this test, so nobody knows if it can be sent"
                );
                self.plan.default_errors.push(refused);
            }
        }
        Ok(())
    }

    fn usable_default(&mut self, hook: &Hook, place: (usize, usize), path: &str) -> bool {
        if let Err(reason) = self.try_default(hook, place, path) {
            let refused = format!("The default of {path} can't be sent, {reason}");
            self.plan.default_errors.push(refused);
            return false;
        }
        true
    }

    fn change(&mut self, path: &str, kind: PakChangeKind) -> Result<usize, PakError> {
        self.budget
            .charge(size_of::<PakChange>() + 2 * path.len())?;
        self.plan.changes.push(PakChange {
            path: PakPath::read_in(&self.prefix, path),
            kind,
        });
        Ok(self.plan.changes.len() - 1)
    }
}

fn rename_hint(removed: &[(&Part<'_>, usize)]) -> String {
    let first = removed[0].0.name;
    if removed.len() == 1 {
        return format!(
            "{first} is only in what's saved. If that's the same one with another name, put `#[pak(was = \"{first}\")]` on it"
        );
    }

    let names = match removed.len() < 5 {
        true => {
            let names: Vec<_> = removed.iter().map(|(part, _)| part.name).collect();
            names.join(" and ")
        }
        false => format!("{} fields", removed.len()),
    };
    format!(
        "{names} are only in what's saved. If it's one of those, say which with `#[pak(was = \"{first}\")]`"
    )
}
