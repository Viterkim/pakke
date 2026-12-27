use super::{Fields, Pair, Place, Plan, Planner, Step, names::Mixed};
use crate::{PakError, PakField, old_shape::shape::written, types::Budget};
use alloc::{
    borrow::ToOwned,
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};

pub struct Problem {
    pub field: String,
    pub reason: String,
    path: Vec<PakField>,
    tag: usize,
    pub when: When,
    #[cfg(feature = "std")]
    pub hint: String,
    fix: Fix,
    unrecoverable: bool,
}
impl Problem {
    pub fn text(&self) -> String {
        match self.field.as_str() {
            "" => format!("this {}", self.reason),
            field => format!("{field} {}", self.reason),
        }
    }

    #[cfg(feature = "std")]
    pub fn in_file(&self) -> String {
        match self.when {
            When::Longer(max) => format!("more than {max} in {}", self.field),
            When::Variant => self.field.clone(),
            When::Always => self.text(),
        }
    }

    #[cfg(feature = "std")]
    pub fn when(&self, path: &str) -> String {
        let field = &self.field;
        match (self.when, field == path) {
            (When::Longer(max), true) => format!("there's more than {max} in it"),
            (When::Longer(max), false) => format!("there's more than {max} in {field}"),
            (When::Variant | When::Always, true) => "there's something in it".to_owned(),
            (When::Variant | When::Always, false) => format!("{field} is in it"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum When {
    Always,
    Variant,
    Longer(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fix {
    Field,
    Variant,
    Place,
    Key,
    Whole,
    NoHint,
}
impl Fix {
    fn is_on_field(self) -> bool {
        match self {
            Self::Field | Self::Variant | Self::Place => true,
            Self::Key | Self::Whole | Self::NoHint => false,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::Field => {
                "To keep it, leave the old field there, give the new one another name and a `#[pak(default)]`, and move it over yourself."
            }
            Self::Variant => {
                "To keep one in a variant, leave the old variant there, give the new one another name and move it over yourself."
            }
            Self::Place => {
                "To keep one without a name, leave it where it is, put the new one at the end with a `#[pak(default)]`, and move it over yourself."
            }
            Self::Key => {
                "Two keys could reset to the same one, so for those `#[pak(reset)]` goes on the field with the whole map or set and throws all of it away. To keep it, leave that field there, give the new one another name and a `#[pak(default)]`, and move it over yourself."
            }
            Self::Whole => {
                "Without a field around it there's no place for a `#[pak(reset)]`. Keep the old type for what's saved and make the new one out of it yourself."
            }
            Self::NoHint => "",
        }
    }
}

pub fn format_problems(problems: &[&Problem]) -> (Vec<String>, Vec<&'static str>) {
    let mut seen = BTreeSet::new();
    let mut by_reason = BTreeMap::new();
    let mut lines: Vec<(String, Vec<&str>)> = Vec::new();
    for problem in problems {
        let field = match problem.path.last() {
            Some(field) => (field.ty, problem.tag, field.name),
            None => ("", 0, problem.field.as_str()),
        };
        if !seen.insert((field, &problem.reason)) {
            continue;
        }

        let line = *by_reason.entry(&problem.reason).or_insert(lines.len());
        match lines.get_mut(line) {
            Some((_, others)) => others.push(&problem.field),
            None => lines.push((problem.text(), Vec::new())),
        }
    }
    let lines = lines.into_iter().map(|(line, others)| {
        if others.is_empty() {
            return line;
        }
        let others: Vec<_> = others.chunks(10).map(|few| few.join(", ")).collect();
        format!("{line}. The same with {}", others.join(",\n    "))
    });

    let fixes: BTreeSet<_> = problems.iter().map(|problem| problem.fix).collect();
    let reset = fixes.iter().any(|fix| fix.is_on_field());
    let reset = reset.then_some("`#[pak(reset)]` on the field throws the saved value away.");
    let texts = reset.into_iter().chain(fixes.into_iter().map(Fix::text));
    (
        lines.collect(),
        texts.filter(|text| !text.is_empty()).collect(),
    )
}

#[derive(Default)]
pub struct Found {
    pub problems: BTreeMap<usize, bool>,
    pub dropped: BTreeSet<(usize, Option<usize>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Visit {
    step: usize,
    reset: Option<usize>,
    certain: bool,
    in_removed_variant: bool,
}
impl Visit {
    fn maybe(self) -> Self {
        Self {
            certain: false,
            ..self
        }
    }
}

impl Plan {
    pub fn incompatibility(&self, budget: &Budget) -> Result<Option<PakError>, PakError> {
        let found = self.find_problems(budget)?;
        let problems = self.in_types(&found);
        let Some(first) = problems.first() else {
            return Ok(None);
        };

        let (mut lines, fixes) = format_problems(&problems);
        lines.extend(fixes.into_iter().map(ToOwned::to_owned));
        let mut error = PakError::type_changed(lines.join("\n"));
        if problems.len() == 1 {
            error.0.path.clone_from(&first.path);
        }
        Ok(Some(error))
    }

    pub fn in_types(&self, found: &Found) -> Vec<&Problem> {
        let problems = found.problems.iter().filter(|(_, in_types)| **in_types);
        problems
            .map(|(&problem, _)| &self.problems[problem])
            .collect()
    }

    pub fn find_problems(&self, budget: &Budget) -> Result<Found, PakError> {
        let mut found = Found::default();
        let mut seen = BTreeSet::new();
        let mut pending = vec![Visit {
            step: 0,
            reset: None,
            certain: false,
            in_removed_variant: false,
        }];

        while let Some(visit) = pending.pop() {
            if !seen.insert(visit) {
                continue;
            }
            budget.charge(size_of::<Visit>() * 4)?;

            match &self.steps[visit.step] {
                Step::Struct(fields) => self.find_fields(fields, visit, &mut found, &mut pending),
                Step::Enum(cases) => {
                    let visit = match cases.all.len() {
                        1 => visit,
                        _ => visit.maybe(),
                    };
                    for case in &cases.all {
                        let removed = match case.problem {
                            Some(problem) => self.problems[problem].when == When::Variant,
                            None => case.change.is_some(),
                        };
                        let visit = Visit {
                            in_removed_variant: visit.in_removed_variant || removed,
                            ..visit
                        };
                        found
                            .dropped
                            .extend(case.change.map(|change| (change, None)));
                        if let Some(problem) = case.problem {
                            self.find_problem(problem, visit, &mut found);
                            if visit.reset.is_none() {
                                continue;
                            }
                        }
                        self.find_fields(&case.fields, visit, &mut found, &mut pending);
                    }
                }
                &Step::Boxed { item: step, .. }
                | &Step::Wrapped { item: step, .. }
                | &Step::Hidden(step) => {
                    pending.push(Visit { step, ..visit });
                }
                &Step::Array { count, item, .. } => {
                    if count > 0 {
                        pending.push(Visit {
                            step: item,
                            ..visit
                        });
                    }
                }
                Step::List(list) => {
                    if let Some(limit) = list.limit {
                        self.find_problem(limit.problem, visit.maybe(), &mut found);
                    }
                    pending.extend(list.items.iter().map(|&step| Visit {
                        step,
                        ..visit.maybe()
                    }));
                }
                Step::Text { limit, .. } => {
                    if let Some(limit) = limit {
                        self.find_problem(limit.problem, visit.maybe(), &mut found);
                    }
                }
                Step::Secret { limit_problems, .. } => {
                    for &problem in limit_problems {
                        self.find_problem(problem, visit.maybe(), &mut found);
                    }
                }
                &Step::Problem { index, skip } => {
                    self.find_problem(index, visit, &mut found);
                    if visit.reset.is_some() {
                        pending.extend(skip.map(|step| Visit { step, ..visit }));
                    }
                }
                Step::Number(..)
                | Step::Bytes(_)
                | Step::Handwritten { .. }
                | Step::Nothing
                | Step::Never => {}
            }
        }
        Ok(found)
    }

    fn find_fields(
        &self,
        fields: &Fields,
        visit: Visit,
        found: &mut Found,
        pending: &mut Vec<Visit>,
    ) {
        for &problem in &fields.missing {
            self.find_problem(problem, visit, found);
        }

        for field in &fields.old {
            let visit = match (field.place, field.change) {
                (Some(_), Some(change)) => Visit {
                    reset: Some(change),
                    certain: true,
                    ..visit
                },
                (None, Some(change)) => {
                    found.dropped.insert((change, None));
                    visit
                }
                (_, None) => visit,
            };
            pending.push(Visit {
                step: field.step,
                ..visit
            });
        }
    }

    fn find_problem(&self, problem: usize, visit: Visit, found: &mut Found) {
        match visit.reset {
            Some(change) if !self.problems[problem].unrecoverable => {
                let when = (!visit.certain).then_some(problem);
                found.dropped.insert((change, when));
            }
            _ => {
                let in_types =
                    self.problems[problem].when == When::Always && !visit.in_removed_variant;
                *found.problems.entry(problem).or_default() |= in_types;
            }
        }
    }
}

impl Planner<'_> {
    pub fn problem(&mut self, pair: &Pair, path: &str, problem: usize) -> Result<Step, PakError> {
        let path = path.to_owned();
        let place = Place {
            link: None,
            ..pair.place
        };
        let skip = self.step((pair.old, None, false), path, place)?;
        Ok(Step::Problem {
            index: problem,
            skip: Some(skip),
        })
    }

    pub fn unrecoverable(
        &mut self,
        link: Option<usize>,
        path: &str,
        reason: String,
    ) -> Result<usize, PakError> {
        let problem = self.problem_at(link, path, reason, Fix::NoHint)?;
        self.plan.problems[problem].unrecoverable = true;
        Ok(problem)
    }

    pub fn changed(&mut self, pair: &Pair, more: &str) -> Result<Step, PakError> {
        let owner = &self.owners[pair.place.owner];
        let (path, link, fix) = (owner.path.clone(), owner.link, owner.fix);
        let mut was = written(self.old, owner.old);
        let mut now = written(self.new, owner.new);
        // A struct and an enum can have the same name.
        if was == now {
            was = self.old[pair.old].label.to_owned();
            now = pair.new.map_or(now, |new| self.new[new].label.to_owned());
        }

        let reason = format!("is saved as {was} and your type wants {now}{more}");
        let problem = self.problem_at(link, &path, reason, fix)?;
        self.problem(pair, &path, problem)
    }

    pub fn mixed(&mut self, pair: &Pair, path: &str, mixed: Mixed) -> Result<usize, PakError> {
        let (reason, fix) = match mixed {
            Mixed::Fields(reason) => (reason.to_owned(), self.owners[pair.place.owner].fix),
            Mixed::Names(reason) => (reason, Fix::NoHint),
        };
        self.problem_at(pair.place.link, path, reason, fix)
    }

    pub fn problem_at(
        &mut self,
        link: Option<usize>,
        path: &str,
        reason: String,
        fix: Fix,
    ) -> Result<usize, PakError> {
        let mut fields = Vec::new();
        let mut next = link;
        while let Some(link) = next {
            fields.push(self.links[link].name);
            next = self.links[link].before;
        }
        fields.reverse();
        let memory = size_of::<Problem>() + path.len() * 2 + reason.len();
        self.budget
            .charge(memory + fields.len() * size_of::<PakField>())?;

        self.plan.problems.push(Problem {
            field: path.to_owned(),
            reason,
            path: fields,
            tag: link.map_or(0, |link| self.links[link].tag),
            when: When::Always,
            #[cfg(feature = "std")]
            hint: String::new(),
            fix,
            unrecoverable: false,
        });
        Ok(self.plan.problems.len() - 1)
    }
}
