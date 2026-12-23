#[cfg(feature = "std")]
mod again;
mod columns;
mod convert;
mod defaults;
#[cfg(feature = "std")]
mod known;
mod plan;
pub mod shape;

pub use defaults::Defaults;

#[cfg(feature = "std")]
use crate::{Encode, explain::reason};
use crate::{Pak, PakError, PakReason, Reader, Writer, memory_budget, own_levels, types::Budget};
#[cfg(feature = "std")]
use again::Asked;
#[cfg(feature = "std")]
use alloc::format;
use alloc::{string::String, vec::Vec};
use convert::{At, CALLS, Convert, Done, NEW_MEMORY};
#[cfg(feature = "std")]
use core::fmt::Write;
use core::{any::type_name, fmt, marker::PhantomData};
use plan::{Hook, Plan, Planner};
#[cfg(feature = "zeroize")]
use shape::Form;
use shape::Node;

/// What happened to the fields of an older file. Both are empty when nothing did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PakChanges {
    /// These got their default, like `Save.volume`.
    pub new: Vec<String>,
    /// These were in the bytes and aren't in the value, so they're lost when you write over the file.
    pub gone: Vec<String>,
}

/// Reads bytes from one older version of `T`, from [`old_shape`].
pub struct OldShape<T> {
    /// `None` when nothing changed.
    way: Option<SharedWay>,
    ty: PhantomData<fn() -> T>,
}
impl<T: Pak> OldShape<T> {
    #[track_caller]
    pub fn decode(&self, bytes: &[u8]) -> Result<(T, PakChanges), (PakError, String)> {
        match Budget::with(|budget| self.read(budget, bytes)) {
            Ok(read) => Ok(read),
            Err(error) => Err(error.reported("decode", type_name::<T>())),
        }
    }

    fn new(budget: &Budget, shape: &str) -> Result<Self, PakError> {
        let now = crate::shape::<T>();
        let shape = shape.trim_end();
        let way = match shape::is_same(shape, &now) {
            true => None,
            false => Some(SharedWay::new(Way::new::<T>(budget, &now, shape)?)),
        };
        Ok(Self {
            way,
            ty: PhantomData,
        })
    }

    fn read(&self, budget: &Budget, bytes: &[u8]) -> Result<(T, PakChanges), PakError> {
        let limit = memory_budget(bytes.len());
        let Some(way) = &self.way else {
            let read = budget.decode(bytes, limit);
            let has_skips = || {
                let now = crate::shape::<T>();
                let limit = memory_budget(now.len());
                let _restore = budget.start(limit, const { own_levels::<T>() })?;
                let nodes = shape::parse(&now, budget)?;
                Ok(Hook::all::<T>(&nodes).skips())
            };
            let value = or_with_more(budget, read, has_skips, |more| {
                budget.decode(bytes, limit.saturating_add(more))
            })?;
            return Ok((value, PakChanges::default()));
        };

        #[cfg(feature = "zeroize")]
        if way.nodes.iter().any(|node| node.form == Form::Secret) {
            budget.saw_message(bytes);
        }

        let convert = || {
            let done = way.convert(budget, const { own_levels::<T>() }, bytes);
            #[cfg(feature = "zeroize")]
            if done.is_err() {
                budget.saw_message(bytes);
            }
            done
        };

        #[cfg(feature = "std")]
        {
            let converted = again::converted(budget, &way.asked, bytes, convert)?;
            #[cfg(feature = "zeroize")]
            if converted.done.writer.bytes.is_secret() {
                budget.saw_message(bytes);
            }

            let limit = limit.saturating_add(converted.done.added as u64);
            let read = |limit| converted.read(|bytes| budget.decode_converted(bytes, limit));
            let value = or_with_more(
                budget,
                read(limit),
                || Ok(way.plan.skips),
                |more| read(limit.saturating_add(more)),
            )?;
            Ok((value, converted.done.changes.clone()))
        }
        #[cfg(not(feature = "std"))]
        {
            let done = convert()?;
            let limit = limit.saturating_add(done.added as u64);
            let read = |limit| budget.decode_converted(&done.writer.bytes, limit);
            let value = or_with_more(
                budget,
                read(limit),
                || Ok(way.plan.skips),
                |more| read(limit.saturating_add(more)),
            )?;
            Ok((value, done.changes))
        }
    }
}
impl<T> fmt::Debug for OldShape<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OldShape<{}>", type_name::<T>())
    }
}

/// The bytes paid for the type as it was, and a `#[pak(skip)]` that got bigger doesn't show in the shape. So those get
/// what every new field gets. Inside another message everybody would try twice, and that doubles with every level.
fn or_with_more<T>(
    budget: &Budget,
    read: Result<T, PakError>,
    has_skips: impl FnOnce() -> Result<bool, PakError>,
    again: impl FnOnce(u64) -> Result<T, PakError>,
) -> Result<T, PakError> {
    match read {
        Err(error)
            if budget.is_outermost() && matches!(error.reason, PakReason::TooMuchMemory { .. }) =>
        {
            match has_skips()? {
                true => again(NEW_MEMORY as u64),
                false => Err(error),
            }
        }
        read => read,
    }
}

/// [`known`] keeps some of these. A chip without atomics has no `Arc`, and nothing to share it with.
#[cfg(feature = "std")]
type SharedWay = alloc::sync::Arc<Way>;
#[cfg(not(feature = "std"))]
type SharedWay = alloc::boxed::Box<Way>;

/// How the old bytes turn into the ones the type has now.
struct Way {
    /// The old type.
    nodes: Vec<Node<'static>>,
    plan: Plan,
    #[cfg(feature = "std")]
    asked: Asked,
}
impl Way {
    fn new<T: Pak>(budget: &Budget, now: &str, shape: &str) -> Result<Self, PakError> {
        let limit = memory_budget(shape.len().saturating_add(now.len()));
        let _restore = budget.start(limit, const { own_levels::<T>() })?;
        let _planning = Planning {
            budget,
            before: budget.left.get(),
        };
        let new = shape::parse(now, budget)?;
        let old = shape::parse(shape, budget)?;
        let plan = Planner::new(&old, &new, &Hook::all::<T>(&new), budget).run()?;
        if let Some(problem) = plan.stuck(budget)? {
            return Err(problem.everywhere());
        }

        Ok(Self {
            nodes: old.into_iter().map(Node::without_text).collect(),
            plan,
            #[cfg(feature = "std")]
            asked: Asked::new(type_name::<T>(), now, shape),
        })
    }

    fn convert(&self, budget: &Budget, levels: usize, bytes: &[u8]) -> Result<Done, PakError> {
        let _restore = budget.start(memory_budget(bytes.len()), levels)?;
        let depth = budget.depth.get();
        let mut reader = Reader {
            rest: bytes,
            total: bytes.len(),
            budget,
            depth,
            secret: budget.in_secret(),
        };
        let mut convert = Convert {
            nodes: &self.nodes,
            plan: &self.plan,
            budget,
            writer: Writer {
                plain: true,
                ..Writer::inside(0)
            },
            depth,
            calls: depth * CALLS,
            tables: 0,
            owed: 0,
            added: 0,
            moves: Vec::new(),
            seen: Vec::new(),
            happened: Vec::new(),
            defaults: 0,
            stuck: false,
            keys: Vec::new(),
        };
        #[cfg(feature = "zeroize")]
        if budget.in_secret() {
            convert.writer.mark_secret();
        }

        convert.value(0, At::Message(&mut reader))?;
        if !reader.rest.is_empty() {
            budget.padding(&reader)?;
        }
        convert.finish()
    }
}

/// With a lot of small messages in a handwritten type the plan is bigger than all of their bytes, and
/// it's gone before the next one starts. So it only pays for the time it took, also when it fails.
struct Planning<'b> {
    budget: &'b Budget,
    before: u64,
}
impl Drop for Planning<'_> {
    fn drop(&mut self) {
        let left = &self.budget.left;
        left.set(self.before - (self.before - left.get()) / 16);
    }
}

/// Reads bytes from an older version of the type, `shape` is what [`shape`](crate::shape()) said when they were written.
///
/// ```rust,ignore
/// #[derive(Pak)]
/// struct Save {
///     name: String,
///     #[pak(default = 80)]
///     volume: u8,
/// }
///
/// let (save, changes) = pakke::decode_from::<Save>(&shape, &bytes)?;
/// ```
///
/// Fields and variants can move, a number can get wider and a `T` can turn into an `Option<T>`. `#[pak(was = "old_name")]` on a field, a variant or a type finds it under the name it had, and a tuple struct or an empty one can't have another name without it. A tuple struct only has places, so there none can go and new ones are at the end. A new field needs a `#[pak(default)]`, or the struct has one for all of them.
///
/// The same default takes over when the type has no place for the old value anymore, so when its variant is gone or it's another type now. An enum can have one for its own variants. Without a default that's an error with the field, but only when there really is one in the bytes. [`assert_shape`](crate::assert_shape()) says what your old files can run into.
///
/// In the key of a map or in a set only a new field gets its default. With one for an old value two keys could turn into the same one, so there that's an error, and so are two that are the same without a field that's gone.
#[track_caller]
pub fn decode_from<T: Pak + 'static>(
    shape: &str,
    bytes: &[u8],
) -> Result<(T, PakChanges), (PakError, String)> {
    let read = |budget: &Budget| {
        #[cfg(feature = "std")]
        if let Some(old) = known::get::<T>(shape) {
            return old.read(budget, bytes);
        }

        let old = OldShape::new(budget, shape);
        #[cfg(feature = "zeroize")]
        if old.is_err() && shape.contains("secret") {
            budget.saw_message(bytes);
        }
        let old = old?;
        #[cfg(feature = "std")]
        known::keep::<T>(shape, &old);
        old.read(budget, bytes)
    };
    match Budget::with(read) {
        Ok(read) => Ok(read),
        Err(error) => Err(error.reported("decode", type_name::<T>())),
    }
}

/// Like [`decode_from`] for a lot of messages from the same version. It only compares the shapes once, and any number of threads can read with it.
///
/// ```rust,ignore
/// let old = pakke::old_shape::<Note>(&shape)?;
/// for row in rows {
///     let (note, changes) = old.decode(&row)?;
/// }
/// ```
#[track_caller]
pub fn old_shape<T: Pak>(shape: &str) -> Result<OldShape<T>, (PakError, String)> {
    match Budget::with(|budget| OldShape::new(budget, shape)) {
        Ok(old) => Ok(old),
        Err(error) => Err(error.reported("decode", type_name::<T>())),
    }
}

/// What `decode_from` would do with bytes from this shape, for the report of a shape that changed.
#[cfg(feature = "std")]
pub fn outlook<T: Encode>(shape: &str) -> String {
    let now = crate::shape::<T>();
    let found = Budget::with(|budget| {
        let _restore = budget.start(u64::MAX, 0)?;
        let new = shape::parse(&now, budget)?;
        let old = shape::parse(shape.trim_end(), budget)?;
        let Some(types) = Hook::all_sent::<T>(&new) else {
            return Ok(None);
        };
        let plan = Planner::new(&old, &new, &types, budget).run()?;
        let found = plan.find(false, budget)?;
        Ok(Some((plan, found)))
    });
    let (plan, found) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return String::new(),
        Err(error) => {
            let error: PakError = error;
            return format!(
                "decode_from can't read old files anymore, {}\n",
                reason(&error)
            );
        }
    };

    let refused = plan.refused.iter().map(|why| format!("{why}\n"));
    let refused: String = refused.collect();
    let problems = |always| {
        let problems = found
            .problems
            .iter()
            .filter(move |found| *found.1 == always);
        problems.map(|(&problem, _)| &plan.problems[problem])
    };
    let mut stuck = problems(true).peekable();
    if stuck.peek().is_some() {
        let mut text = String::from("decode_from can't read old files anymore\n");
        for problem in stuck {
            let _ = writeln!(text, "  {}", problem.text());
        }
        return text + &refused;
    }

    let mut text = String::from("decode_from can still read old files");
    let mut without = Vec::new();
    for &(gone, problem) in &found.gone {
        let path = &plan.changes[gone].path;
        match problem {
            None => without.push(path.clone()),
            Some(_) if found.gone.contains(&(gone, None)) => {}
            Some(problem) => {
                let when = plan.problems[problem].when(path);
                without.push(format!("{path} when {when}"));
            }
        }
    }
    if !without.is_empty() {
        let _ = write!(text, ", without {}", without.join(", "));
    }

    let problems = problems(false).map(|problem| problem.in_file());
    let less = plan.less.iter().map(|less| {
        let (what, path, without) = (less.what, &less.path, &less.without);
        format!("two {what} in {path} that are the same without {without}")
    });
    let shorter = plan.shorter.iter();
    let shorter = shorter.map(|(field, max)| format!("more than {max} in {field}"));
    let never: Vec<_> = problems.chain(less).chain(shorter).collect();
    match never.as_slice() {
        [] => text.push('\n'),
        [never] => {
            let _ = writeln!(text, ", but not one with {never}");
        }
        never => {
            text.push_str(", but not one with\n");
            for never in never {
                let _ = writeln!(text, "  {never}");
            }
        }
    }
    text + &refused
}
