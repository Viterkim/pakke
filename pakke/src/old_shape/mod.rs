mod columns;
mod convert;
mod defaults;
#[cfg(feature = "std")]
mod known;
mod plan;
pub mod shape;

pub use defaults::Defaults;

#[cfg(feature = "std")]
use crate::explain::reason;
use crate::{
    Encode, Pak, PakChange, PakError, PakReason, Reader, SentBytes, Writer, decode::read_varint,
    encode::encode_sent, file::unpack, memory_budget, own_levels, types::Budget,
};
#[cfg(feature = "std")]
use alloc::string::ToString;
use alloc::{borrow::ToOwned, format, string::String, vec::Vec};
use convert::{At, CALLS, Convert, Done, NEW_MEMORY};
#[cfg(feature = "std")]
use core::fmt::Write;
use core::{any::type_name, fmt, marker::PhantomData, mem::discriminant};
use plan::{Hook, Plan, Planner, Types};
#[cfg(feature = "std")]
use plan::{When, told};
use shape::{Form, Node, written};

/// Reads rows from before an update. Call [`old_shape()`] once per saved shape.
///
/// For the shapes of different types in one list, leave the type out with an `.into()`. You can still
/// [`convert`](Self::convert) with those.
pub struct OldShape<T = PakAnyType> {
    way: Option<SharedWay>,
    is_current: bool,
    variants: Vec<String>,
    name: String,
    type_name: &'static str,
    convert: ConvertRow,
    ty: PhantomData<fn() -> T>,
}

/// The type of an [`OldShape`] that can only convert.
pub enum PakAnyType {}

/// Like [`PakAnyType`] for a list where some of the types have a secret, every converted row is a
/// `PakSecretBytes`.
#[cfg(feature = "zeroize")]
pub enum PakAnySecret {}

type Row = (Vec<u8>, Vec<PakChange>);

type ConvertRow = fn(Option<&Way>, &Budget, &str, &[u8]) -> Result<Row, PakError>;

#[doc(hidden)]
pub trait Converted {
    type Sent: SentBytes;
}
impl<T: Encode> Converted for T {
    type Sent = T::Bytes;
}
impl Converted for PakAnyType {
    type Sent = Vec<u8>;
}
#[cfg(feature = "zeroize")]
impl Converted for PakAnySecret {
    type Sent = crate::PakSecretBytes;
}

impl<T: Pak<Bytes = Vec<u8>>> From<OldShape<T>> for OldShape {
    fn from(old: OldShape<T>) -> Self {
        old.without_type()
    }
}
#[cfg(feature = "zeroize")]
impl<T: Pak> From<OldShape<T>> for OldShape<PakAnySecret> {
    fn from(old: OldShape<T>) -> Self {
        old.without_type()
    }
}
impl<T> OldShape<T> {
    fn without_type<Any>(self) -> OldShape<Any> {
        let old = self;
        OldShape {
            way: old.way,
            is_current: old.is_current,
            variants: old.variants,
            name: old.name,
            type_name: old.type_name,
            convert: old.convert,
            ty: PhantomData,
        }
    }
}
impl<T: Pak> OldShape<T> {
    /// Read one message written with this shape, and what's different about it.
    #[track_caller]
    pub fn decode(&self, bytes: &[u8]) -> Result<(T, Vec<PakChange>), (PakError, String)> {
        match Budget::with(|budget| read(self.way.as_deref(), budget, &self.name, bytes)) {
            Ok(read) => Ok(read),
            Err(error) => Err(self.called(error).reported("decode", self.type_name)),
        }
    }
}
impl<T: Converted> OldShape<T> {
    /// The same message in the bytes your type has today, for when you store the rows again. It's been
    /// a `T` once, so [`decode`](crate::decode()) takes them.
    #[track_caller]
    pub fn convert(&self, bytes: &[u8]) -> Result<(T::Sent, Vec<PakChange>), (PakError, String)> {
        let way = self.way.as_deref();
        match Budget::with(|budget| (self.convert)(way, budget, &self.name, bytes)) {
            Ok((bytes, changes)) => Ok((T::Sent::from_vec(bytes), changes)),
            Err(error) => Err(self.called(error).reported("convert", self.type_name)),
        }
    }
}
impl<T> OldShape<T> {
    #[cold]
    fn called(&self, mut error: PakError) -> PakError {
        error.0.called = Some(self.name.clone());
        error
    }

    /// Which variant a message is, by the name it had back then. It only looks at the first bytes, so
    /// you can leave out the ones you removed. `None` when the old type wasn't an enum.
    pub fn variant(&self, bytes: &[u8]) -> Option<&str> {
        let mut bytes = bytes;
        let tag = read_varint(&mut bytes).ok()?;
        let name = self.variants.get(usize::try_from(tag).ok()?)?;
        Some(name)
    }

    /// Whether the rows already are the bytes your type has today, so there's nothing to convert. A new
    /// name or a higher limit still counts as current.
    ///
    /// The shape doesn't know about a `check`, so keep reading the rows with [`decode`](Self::decode) from
    /// here. That one uses your `#[pak(reset)]`s.
    pub fn is_current(&self) -> bool {
        self.is_current
    }
}
impl<T> fmt::Debug for OldShape<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OldShape<{}>", self.type_name)
    }
}

fn way<T: Pak>(
    budget: &Budget,
    shape: &str,
    bytes: usize,
    name: Name<'_>,
) -> Result<Option<SharedWay>, PakError> {
    let now = crate::shape::<T>();
    let shape = shape.trim_end();
    if shape == now.trim_end() {
        return Ok(None);
    }

    let way = Way::new::<T>(budget, &now, shape, bytes, name)?;
    Ok((!way.plan.does_nothing()).then(|| SharedWay::new(way)))
}

fn read<T: Pak>(
    way: Option<&Way>,
    budget: &Budget,
    name: &str,
    bytes: &[u8],
) -> Result<(T, Vec<PakChange>), PakError> {
    let limit = memory_budget(bytes.len());
    let Some(way) = way else {
        let read = budget.decode(bytes, limit);
        // The type can refuse more than it used to with the same shape, and a `reset` can catch that.
        if is_refused(&read, budget)
            && let Some(way) = Way::to_itself::<T>(budget, name)?
        {
            return again(&way, budget, bytes);
        }

        let has_skips = || {
            let now = crate::shape::<T>();
            Ok(Hook::all::<T>(&mut shape::parse_ours(&now)?).skips())
        };
        let value = or_with_more(budget, read, has_skips, |more| {
            budget.decode(bytes, limit.saturating_add(more))
        })?;
        return Ok((value, Vec::new()));
    };

    let done = way.convert::<T>(budget, bytes, false)?;
    let value = way.read(budget, &done, limit);
    if way.plan.has_resets && is_refused(&value, budget) {
        return again(way, budget, bytes);
    }
    Ok((value?, done.changes))
}

/// Only the outermost message tries again, or the work doubles with every level.
fn is_refused<T>(read: &Result<T, PakError>, budget: &Budget) -> bool {
    match read {
        Ok(_) => false,
        Err(error) => budget.is_outermost() && error.said_no(),
    }
}

fn again<T: Pak>(
    way: &Way,
    budget: &Budget,
    bytes: &[u8],
) -> Result<(T, Vec<PakChange>), PakError> {
    let done = way.convert::<T>(budget, bytes, true)?;
    let value = way.read(budget, &done, memory_budget(bytes.len()))?;
    Ok((value, done.changes))
}

fn convert<T: Pak>(
    way: Option<&Way>,
    budget: &Budget,
    name: &str,
    bytes: &[u8],
) -> Result<Row, PakError> {
    let Some(way) = way else {
        if let Ok(true) = fits(budget, || {
            budget.decode::<T>(bytes, memory_budget(bytes.len()))
        }) {
            return Ok((bytes.to_vec(), Vec::new()));
        }

        let (value, changes) = read::<T>(None, budget, name, bytes)?;
        return encoded(value, changes);
    };

    let done = way.convert::<T>(budget, bytes, false)?;
    if !done.packs && done.writer.bytes.len() <= T::MAX_BYTES {
        let limit = memory_budget(done.writer.bytes.len());
        match fits(budget, || {
            budget.decode_converted::<T>(&done.writer.bytes, limit)
        }) {
            Ok(true) => {
                #[cfg(feature = "zeroize")]
                let bytes = done.writer.bytes.into_vec();
                #[cfg(not(feature = "zeroize"))]
                let bytes = done.writer.bytes;
                return Ok((bytes, done.changes));
            }
            Ok(false) => {}
            Err(error)
                if error.said_no() || matches!(error.reason, PakReason::TooMuchMemory { .. }) => {}
            Err(error) => return Err(error),
        }
    }

    let (value, changes) = read::<T>(Some(way), budget, name, bytes)?;
    encoded(value, changes)
}

/// When there's a secret in it and `T::Bytes` isn't wiped, `encode` has to refuse it.
fn fits<T: Pak>(
    budget: &Budget,
    read: impl FnOnce() -> Result<T, PakError>,
) -> Result<bool, PakError> {
    let (value, secrets) = budget.watch(read);
    value?.wipe(true);
    Ok(T::Bytes::SECRET || secrets.is_empty())
}

fn encoded<T: Pak>(value: T, changes: Vec<PakChange>) -> Result<Row, PakError> {
    let mut value = value;
    let encoded = encode_sent(&value);
    value.wipe(true);
    Ok((encoded?.into_unwiped_vec(), changes))
}

/// A `#[pak(skip)]` field that got bigger isn't in the shape and the old bytes didn't pay for it, so it
/// gets the same extra memory as a new field.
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

// A chip without atomics has no `Arc`.
#[cfg(feature = "std")]
type SharedWay = alloc::sync::Arc<Way>;
#[cfg(not(feature = "std"))]
type SharedWay = alloc::boxed::Box<Way>;

#[derive(Clone, Copy, PartialEq)]
enum Name<'n> {
    Any(&'n str),
    Same,
}
impl<'n> Name<'n> {
    fn called(self) -> &'n str {
        match self {
            Self::Any(name) => name,
            Self::Same => "",
        }
    }
}

const PLAN_MEMORY: usize = 2048;
const CASE_MEMORY: usize = 512;
const PLACES_MEMORY: usize = 64 << 20;

struct Way {
    nodes: Vec<Node<'static>>,
    plan: Plan,
}
impl Way {
    fn new<T: Pak>(
        budget: &Budget,
        now: &str,
        shape: &str,
        bytes: usize,
        name: Name<'_>,
    ) -> Result<Self, PakError> {
        let mut new = shape::parse_ours(now)?;
        let types = Hook::all::<T>(&mut new);
        let ours = new
            .iter()
            .map(|node| PLAN_MEMORY + node.variants.len() * CASE_MEMORY);
        let ours = PLACES_MEMORY + ours.sum::<usize>();
        let limit = memory_budget(bytes).saturating_add(ours as u64);
        let _restore = budget.start(limit, const { own_levels::<T>() })?;
        let _planning = Planning {
            budget,
            before: budget.left.get(),
        };
        let old = shape::parse(shape, budget)?;
        let other_type = match name {
            Name::Any(_) => None,
            Name::Same => {
                same_name(&old, &new, &types)?;
                match namesake(&old, &new, &types) {
                    // With a default for everything another type reads as an empty one, and the next save loses the file.
                    Some((0, error)) => return Err(error),
                    Some((_, error)) => Some(error),
                    None => None,
                }
            }
        };

        let plan = Planner::new(&old, &new, &types, budget).run(0, 0, name.called())?;
        if let Some(error) = plan.stuck(budget)? {
            return Err(other_type.unwrap_or(error));
        }

        Ok(Self {
            nodes: old.into_iter().map(Node::without_text).collect(),
            plan,
        })
    }

    fn to_itself<T: Pak>(budget: &Budget, name: &str) -> Result<Option<Self>, PakError> {
        let now = crate::shape::<T>();
        match Hook::all::<T>(&mut shape::parse_ours(&now)?).has_resets() {
            true => Self::new::<T>(budget, &now, &now, now.len(), Name::Any(name)).map(Some),
            false => Ok(None),
        }
    }

    fn convert<T: Pak>(&self, budget: &Budget, bytes: &[u8], asks: bool) -> Result<Done, PakError> {
        let done = self.go(
            budget,
            const { own_levels::<T>() },
            T::MAX_BYTES,
            bytes,
            asks,
        );
        #[cfg(feature = "zeroize")]
        if done
            .as_ref()
            .map_or(true, |done| done.writer.bytes.is_secret())
        {
            budget.saw_message(bytes);
        }
        done
    }

    fn read<T: Pak>(&self, budget: &Budget, done: &Done, limit: u64) -> Result<T, PakError> {
        let limit = limit.saturating_add(done.added as u64);
        let read = |limit| budget.decode_converted(&done.writer.bytes, limit);
        or_with_more(
            budget,
            read(limit),
            || Ok(self.plan.skips),
            |more| read(limit.saturating_add(more)),
        )
    }

    fn go(
        &self,
        budget: &Budget,
        levels: usize,
        max: usize,
        bytes: &[u8],
        asks: bool,
    ) -> Result<Done, PakError> {
        let _restore = budget.start(memory_budget(bytes.len()), levels)?;
        budget.within(bytes.len(), max, crate::WHOLE)?;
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
            packs: false,
            asks,
            moves: Vec::new(),
            seen: Vec::new(),
            happened: Vec::new(),
            resets: 0,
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

fn same_name(old: &[Node<'_>], new: &[Node<'_>], types: &Types) -> Result<(), PakError> {
    let (was, now) = outermost(old, new);
    let (before, after) = (&old[was], &new[now]);
    let is_same = match (before.is_yours(), after.is_yours()) {
        (true, true) => before.name() == after.name() || types.was_called(now, before.name()),
        (false, false) => discriminant(&before.form) == discriminant(&after.form),
        (true, false) | (false, true) => false,
    };
    if is_same {
        return Ok(());
    }

    Err(PakReason::OtherType {
        saved: written(old, 0),
        wanted: written(new, 0),
    }
    .into())
}

/// Two modules can both have a `Save` and the file only has that name, so this looks at how many of the
/// fields are the same.
fn namesake(old: &[Node<'_>], new: &[Node<'_>], types: &Types) -> Option<(usize, PakError)> {
    let (was, now) = outermost(old, new);
    let (before, after) = (&old[was], &new[now]);
    if before.form != after.form || !before.is_yours() || !after.is_yours() {
        return None;
    }

    let [names, today] = [before, after].map(Node::names);
    let is_same = |name: &&&str| today.contains(name) || types.has_was(now, name);
    let shared = names.iter().filter(is_same).count();
    let is_place = |name: &&str| name.starts_with(|letter: char| letter.is_ascii_digit());
    if names.iter().any(is_place) || shared * 2 >= names.len().min(today.len()) {
        return None;
    }

    let listed = |node: &Node<'_>, names: &[&str]| {
        let few = names[..names.len().min(4)].join(", ");
        let more = if names.len() > 4 { ", .." } else { "" };
        format!("{} {{ {few}{more} }}", node.name())
    };
    let other = PakReason::OtherType {
        saved: listed(before, &names),
        wanted: listed(after, &today),
    };
    Some((shared, other.into()))
}

fn outermost(old: &[Node<'_>], new: &[Node<'_>]) -> (usize, usize) {
    let item = |node: &Node<'_>| {
        let part = node
            .variants
            .last()
            .and_then(|variant| variant.parts.first());
        part.map(|part| part.node)
    };

    let (mut was, mut now) = (0, 0);
    // Stops a type that holds itself.
    for _ in 0..old.len() + new.len() {
        let (before, after) = (&old[was], &new[now]);
        let (inner, outer) = match (before.form, after.form) {
            (Form::Boxed, _) => (item(before), Some(now)),
            (_, Form::Boxed) => (Some(was), item(after)),
            (Form::Secret, Form::Secret)
            | (Form::List | Form::Array(_), Form::List)
            | (Form::Array(_), Form::Array(_))
            | (Form::Set, Form::Set) => (item(before), item(after)),
            (_, Form::Secret) => (Some(was), item(after)),
            _ if before.is_option() && after.is_option() => (item(before), item(after)),
            _ if after.is_option() => (Some(was), item(after)),
            _ => break,
        };
        let Some(next) = inner.zip(outer) else {
            break;
        };
        (was, now) = next;
    }
    (was, now)
}

pub fn read_current<T: Pak>(
    budget: &Budget,
    bytes: &[u8],
) -> Result<(T, Vec<PakChange>), PakError> {
    read(None, budget, "", bytes)
}

pub fn read_file<T: Pak + 'static>(
    budget: &Budget,
    packed: &[u8],
    bytes: &[u8],
) -> Result<(T, Vec<PakChange>), PakError> {
    #[cfg(feature = "std")]
    if let Some(way) = known::get::<T>(packed) {
        // Inside another message the shape still has to fit in what's left of its budget.
        if !budget.is_outermost() {
            unpack(budget, packed)?;
        }
        return read(way.as_deref(), budget, "", bytes);
    }

    let shape = unpack(budget, packed)?;
    let way = way::<T>(budget, &shape, packed.len(), Name::Same);
    #[cfg(feature = "zeroize")]
    if way.is_err() && shape.contains("secret") {
        budget.saw_message(bytes);
    }
    let way = way?;
    #[cfg(feature = "std")]
    known::keep::<T>(packed, shape.len(), &way);
    read(way.as_deref(), budget, "", bytes)
}

/// Reads a lot of rows from the same version. Keep the [`shape`](crate::shape()) next to them once
/// and pass it here after an update, it fails when your type can't read those rows.
///
/// It follows the same rules as [`load`](crate::load()), only the outermost type can have another name.
/// You can share the result across threads.
///
/// `name` is what you call the rows, like their table. Changes and errors start with it, so a `u16` in
/// your settings says `zoom was reset`.
#[track_caller]
pub fn old_shape<T: Pak>(name: &str, shape: &str) -> Result<OldShape<T>, (PakError, String)> {
    let compared = Budget::with(|budget| {
        if is_shape(name) {
            return Err(PakError::new(MIXED_UP));
        }

        let way = way::<T>(budget, shape, shape.len(), Name::Any(name))?;
        let _restore = budget.start(memory_budget(shape.len()), 0)?;
        let nodes = shape::parse(shape.trim_end(), budget)?;
        Ok(OldShape {
            is_current: way.as_ref().is_none_or(|way| way.plan.same_bytes),
            way,
            variants: variants(&nodes),
            name: name.to_owned(),
            type_name: type_name::<T>(),
            convert: convert::<T>,
            ty: PhantomData,
        })
    });
    match compared {
        Ok(old) => Ok(old),
        Err(error) => {
            let mut error: PakError = error;
            if !error.path.is_empty() || !error.said_no() {
                error.0.called = Some(name.to_owned());
            }
            Err(error.reported("old_shape", type_name::<T>()))
        }
    }
}

const MIXED_UP: &str = "the first argument is the shape and the name goes there, so swap them";

fn is_shape(name: &str) -> bool {
    name.starts_with("format ")
}

fn variants(nodes: &[Node<'_>]) -> Vec<String> {
    let mut node = &nodes[0];
    for _ in nodes {
        match (node.form, node.parts()) {
            (Form::Boxed, [item]) => node = &nodes[item.node],
            _ => break,
        }
    }

    match node.form == Form::Enum && node.is_named() {
        true => {
            let names = node.variants.iter();
            names.map(|variant| variant.name.to_owned()).collect()
        }
        false => Vec::new(),
    }
}

/// Tells a person what happens to rows with an old shape when they're read as a `T` now, and what to do
/// about the ones that can't be. It only looks at the types, so you don't need any rows for it.
/// [`assert_shape`](crate::assert_shape()) says the same in a test.
///
/// It catches a default that panics and says which one it was.
#[cfg(feature = "std")]
pub fn compare_shape<T: Encode>(name: &str, shape: &str) -> String {
    match is_shape(name) {
        true => format!("{MIXED_UP}\n"),
        false => compared::<T>(shape, Name::Any(name)),
    }
}

#[cfg(feature = "std")]
pub fn compare_file<T: Encode>(shape: &str) -> String {
    compared::<T>(shape, Name::Same)
}

#[cfg(feature = "std")]
fn compared<T: Encode>(shape: &str, name: Name<'_>) -> String {
    let (can, cant) = match name {
        Name::Any(_) => ("What's saved can be read", "What's saved can't be read"),
        Name::Same => (
            "Old files can still be read",
            "Old files can't be read anymore",
        ),
    };
    let now = crate::shape::<T>();
    let found = Budget::with(|budget| {
        let _restore = budget.start(u64::MAX, 0)?;
        let mut new = shape::parse_ours(&now)?;
        let old = shape::parse(shape.trim_end(), budget)?;
        let Some(types) = Hook::all_sent::<T>(&mut new) else {
            return Ok(None);
        };
        let plan = Planner::new(&old, &new, &types, budget).run(0, 0, name.called())?;
        let found = plan.find_problems(budget)?;

        let mut renames = String::new();
        for rename in &plan.renames {
            let (was, now) = rename.nodes;
            let moved = Planner::new(&old, &new, &types, budget).run(was, now, "")?;
            if moved.in_types(&moved.find_problems(budget)?).is_empty() {
                let _ = writeln!(
                    renames,
                    "{} is only in what's saved and {} is only in your type. Renamed? Then `#[pak(was = \"{}\")]`",
                    plan.changes[rename.gone].path, plan.changes[rename.new].path, rename.was
                );
            }
        }
        if name == Name::Same && same_name(&old, &new, &types).is_err() {
            let (was, now) = outermost(&old, &new);
            let (was, now) = (&old[was], &new[now]);
            if was.is_yours() && now.is_yours() {
                let (was, now) = (was.name(), now.name());
                let _ = writeln!(
                    renames,
                    "load says it's another type now, for that put `#[pak(was = \"{was}\")]` on {now}"
                );
            }
        }

        if name == Name::Same
            && let Some((0, _)) = namesake(&old, &new, &types)
        {
            renames.push_str("load says it's another type now, nothing in it is called what it was. Put a `#[pak(was = \"..\")]` on what's still there\n");
        }

        let mut lower = Vec::new();
        if !new[0].has_length() && new[0].max < old[0].max {
            lower.push(format!("{} {}", new[0].max, crate::WHOLE));
        }
        if new[0].max_items < old[0].max_items {
            lower.push(format!("{} {}", new[0].max_items, crate::ITEMS));
        }
        Ok(Some((plan, found, renames, lower)))
    });
    let (plan, found, renames, lower) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return String::new(),
        Err(error) => {
            let error: PakError = error;
            return format!("{cant}, {}\n", reason(&error));
        }
    };

    let refused = plan.refused.iter().map(|why| format!("{why}\n"));
    let gone = found
        .problems
        .keys()
        .map(|&problem| &plan.problems[problem]);
    let gone = gone.filter(|problem| problem.when == When::Variant);
    let gone =
        gone.map(|problem| format!("{} isn't in your type{}\n", problem.field, problem.ways));
    let hints = renames + &refused.collect::<String>() + &gone.collect::<String>();
    let stuck = plan.in_types(&found);
    if !stuck.is_empty() {
        let mut text = format!("{cant}\n");
        let (lines, fixes) = told(&stuck);
        for line in lines {
            let _ = writeln!(text, "  {line}");
        }
        for fix in fixes {
            let _ = writeln!(text, "{fix}");
        }
        return text + &hints;
    }

    let mut text = String::from(can);
    let mut without = Vec::new();
    for &(gone, problem) in &found.gone {
        let path = plan.changes[gone].path.to_string();
        match problem {
            None => without.push(path),
            Some(_) if found.gone.contains(&(gone, None)) => {}
            Some(problem) => {
                let when = plan.problems[problem].when(&path);
                without.push(format!("{path} when {when}"));
            }
        }
    }
    if !without.is_empty() {
        let _ = write!(text, ", without {}", without.join(", "));
    }

    let problems = found.problems.iter();
    let problems = problems.map(|(&problem, _)| plan.problems[problem].in_file());
    let less = plan.less.iter().map(|less| {
        let (what, path, without) = (less.what, &less.path, &less.without);
        format!("two {what} in {path} that are the same without {without}")
    });
    let shorter = plan.shorter.iter();
    let shorter = shorter.map(|(field, max)| format!("more than {max} in {field}"));
    let lower = lower.iter().map(|max| format!("more than {max}"));
    let never: Vec<_> = problems.chain(less).chain(shorter).chain(lower).collect();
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
    text + &hints
}
