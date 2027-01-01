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
    Encode, Pak, PakChange, PakError, PakReason, Reader, SentBytes, Writer,
    decode::read_varint,
    encode::{Effort, encode_sent},
    file::unpack,
    memory_budget, own_levels,
    types::Budget,
};
#[cfg(feature = "std")]
use alloc::string::ToString;
use alloc::{borrow::ToOwned, format, string::String, vec::Vec};
use convert::{At, CALLS, Convert, ConvertedRow, NEW_MEMORY};
#[cfg(feature = "std")]
use core::fmt::Write;
use core::{any::type_name, fmt, marker::PhantomData, mem::discriminant};
use plan::{Hook, Plan, Planner, Types};
#[cfg(feature = "std")]
use plan::{When, format_problems};
use shape::{Form, Node, written};

/// Stores the conversion plan for a saved [`shape`](crate::shape()). Call [`old_shape()`] once per shape.
///
/// To [`convert`](Self::convert) rows of different types, put each `OldShape<T>` in a
/// `Vec<OldShape>` with `.into()`. Use `Vec<OldShape<PakAnySecret>>` if any type contains secrets.
pub struct OldShape<T = PakAnyType> {
    migration: Option<SharedMigration>,
    is_current: bool,
    variants: Vec<String>,
    name: String,
    type_name: &'static str,
    convert: ConvertRow,
    ty: PhantomData<fn() -> T>,
}

/// An [`OldShape`] without a `T` can [`convert`](OldShape::convert) rows but can't decode them.
pub enum PakAnyType {}

/// Like [`PakAnyType`] for a mix of plain and secret types. [`OldShape::convert`] returns `PakSecretBytes` for
/// every row.
#[cfg(feature = "zeroize")]
pub enum PakAnySecret {}

type Row = (Vec<u8>, Vec<PakChange>);

type ConvertRow = fn(Option<&Migration>, &Budget, &str, &[u8]) -> Result<Row, PakError>;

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
        OldShape {
            migration: self.migration,
            is_current: self.is_current,
            variants: self.variants,
            name: self.name,
            type_name: self.type_name,
            convert: self.convert,
            ty: PhantomData,
        }
    }
}
impl<T: Pak> OldShape<T> {
    /// Reads a row as `T`. The [changes](PakChange) only cover this row.
    #[track_caller]
    pub fn decode(&self, bytes: &[u8]) -> Result<(T, Vec<PakChange>), (PakError, String)> {
        match Budget::with(|budget| read(self.migration.as_deref(), budget, &self.name, bytes)) {
            Ok(read) => Ok(read),
            Err(error) => Err(self.with_name(error).reported("decode", self.type_name)),
        }
    }
}
impl<T: Converted> OldShape<T> {
    /// Rewrites a row so you can store it and use [`decode`](crate::decode()) next time.
    #[track_caller]
    pub fn convert(&self, bytes: &[u8]) -> Result<(T::Sent, Vec<PakChange>), (PakError, String)> {
        let migration = self.migration.as_deref();
        match Budget::with(|budget| (self.convert)(migration, budget, &self.name, bytes)) {
            Ok((bytes, changes)) => Ok((T::Sent::from_vec(bytes), changes)),
            Err(error) => Err(self.with_name(error).reported("convert", self.type_name)),
        }
    }
}
impl<T> OldShape<T> {
    #[cold]
    fn with_name(&self, mut error: PakError) -> PakError {
        error.0.prefix = Some(self.name.clone());
        error
    }

    /// The saved variant name. Reads only the tag so you can skip removed variants before decoding. Returns
    /// `None` for a missing or invalid tag or a type without named variants.
    pub fn variant(&self, bytes: &[u8]) -> Option<&str> {
        let mut bytes = bytes;
        let tag = read_varint(&mut bytes).ok()?;
        let index = usize::try_from(tag).ok()?;
        self.variants.get(index).map(String::as_str)
    }

    /// True when the bytes need no conversion, e.g. after a rename or raising a limit.
    ///
    /// Keep using [`OldShape::decode`] for `#[pak(reset)]`. A stricter `check` can reject a row
    /// without changing the shape.
    pub fn is_current(&self) -> bool {
        self.is_current
    }
}
impl<T> fmt::Debug for OldShape<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OldShape<{}>", self.type_name)
    }
}

fn plan_migration<T: Pak>(
    budget: &Budget,
    shape: &str,
    bytes: usize,
    name: Name<'_>,
) -> Result<Option<SharedMigration>, PakError> {
    let now = crate::shape::<T>();
    let shape = shape.trim_end();
    if shape == now.trim_end() {
        return Ok(None);
    }

    let new = Current::of::<T>(&now)?;
    let migration = Migration::new(budget, new, shape, bytes, name)?;
    Ok((!migration.plan.can_skip()).then(|| SharedMigration::new(migration)))
}

fn read<T: Pak>(
    migration: Option<&Migration>,
    budget: &Budget,
    name: &str,
    bytes: &[u8],
) -> Result<(T, Vec<PakChange>), PakError> {
    let limit = memory_budget(bytes.len());
    let Some(migration) = migration else {
        let read = budget.decode(bytes, limit);
        if should_retry(&read, budget)
            && let Some(migration) = Migration::for_resets::<T>(budget, name)?
        {
            return retry_with_checks(&migration, budget, bytes);
        }

        let has_skips = || {
            let now = crate::shape::<T>();
            Ok(Hook::all::<T>(&mut shape::parse_current(&now)?).skips())
        };
        let value = retry_skipped_fields(budget, read, has_skips, |more| {
            budget.decode(bytes, limit.saturating_add(more))
        })?;
        return Ok((value, Vec::new()));
    };

    let converted = migration.convert::<T>(budget, bytes, false)?;
    let value = migration.read(budget, &converted, limit);
    if migration.plan.has_resets && should_retry(&value, budget) {
        return retry_with_checks(migration, budget, bytes);
    }
    Ok((value?, converted.changes))
}

// Retrying nested messages would double the work at each level.
fn should_retry<T>(read: &Result<T, PakError>, budget: &Budget) -> bool {
    match read {
        Ok(_) => false,
        Err(error) => budget.is_outermost() && error.is_rejection(),
    }
}

fn retry_with_checks<T: Pak>(
    migration: &Migration,
    budget: &Budget,
    bytes: &[u8],
) -> Result<(T, Vec<PakChange>), PakError> {
    let converted = migration.convert::<T>(budget, bytes, true)?;
    let value = migration.read(budget, &converted, memory_budget(bytes.len()))?;
    Ok((value, converted.changes))
}

fn convert<T: Pak>(
    migration: Option<&Migration>,
    budget: &Budget,
    name: &str,
    bytes: &[u8],
) -> Result<Row, PakError> {
    let Some(migration) = migration else {
        if let Ok(true) = can_reuse_bytes(budget, || {
            budget.decode::<T>(bytes, memory_budget(bytes.len()))
        }) {
            return Ok((bytes.to_vec(), Vec::new()));
        }

        let (value, changes) = read::<T>(None, budget, name, bytes)?;
        return encoded(value, changes);
    };

    let converted = migration.convert::<T>(budget, bytes, false)?;
    if !converted.packs && converted.writer.bytes.len() <= T::MAX_BYTES {
        let limit = memory_budget(converted.writer.bytes.len());
        match can_reuse_bytes(budget, || {
            budget.decode_converted::<T>(&converted.writer.bytes, limit)
        }) {
            Ok(true) => {
                #[cfg(feature = "zeroize")]
                let bytes = converted.writer.bytes.into_vec();
                #[cfg(not(feature = "zeroize"))]
                let bytes = converted.writer.bytes;
                return Ok((bytes, converted.changes));
            }
            Ok(false) => {}
            Err(error)
                if error.is_rejection()
                    || matches!(error.reason, PakReason::TooMuchMemory { .. }) => {}
            Err(error) => return Err(error),
        }
    }

    let (value, changes) = read::<T>(Some(migration), budget, name, bytes)?;
    encoded(value, changes)
}

// Reencode undeclared secrets so `encode` can reject them.
fn can_reuse_bytes<T: Pak>(
    budget: &Budget,
    read: impl FnOnce() -> Result<T, PakError>,
) -> Result<bool, PakError> {
    let (value, secrets) = budget.watch(read);
    value?.wipe(true);
    Ok(<T::Bytes as SentBytes>::SECRET || secrets.is_empty())
}

fn encoded<T: Pak>(mut value: T, changes: Vec<PakChange>) -> Result<Row, PakError> {
    let encoded = encode_sent(&value);
    value.wipe(true);
    Ok((encoded?.into_unwiped_vec(), changes))
}

fn retry_skipped_fields<T>(
    budget: &Budget,
    read: Result<T, PakError>,
    has_skips: impl FnOnce() -> Result<bool, PakError>,
    retry: impl FnOnce(u64) -> Result<T, PakError>,
) -> Result<T, PakError> {
    if let Err(error) = &read
        && budget.is_outermost()
        && matches!(error.reason, PakReason::TooMuchMemory { .. })
        && has_skips()?
    {
        return retry(NEW_MEMORY as u64);
    }

    read
}

#[cfg(feature = "std")]
type SharedMigration = alloc::sync::Arc<Migration>;
#[cfg(not(feature = "std"))]
type SharedMigration = alloc::boxed::Box<Migration>;

#[derive(Clone, Copy, PartialEq)]
enum Name<'n> {
    Any(&'n str),
    Same,
}
impl<'n> Name<'n> {
    fn prefix(self) -> &'n str {
        match self {
            Self::Any(name) => name,
            Self::Same => "",
        }
    }
}

const PLAN_MEMORY: usize = 2048;
const CASE_MEMORY: usize = 512;
const PLACES_MEMORY: usize = 64 << 20;

struct Current<'a> {
    nodes: Vec<Node<'a>>,
    types: Types,
    levels: usize,
}
impl<'a> Current<'a> {
    fn of<T: Pak>(shape: &'a str) -> Result<Self, PakError> {
        let mut nodes = shape::parse_current(shape)?;
        let types = Hook::all::<T>(&mut nodes);
        Ok(Self {
            nodes,
            types,
            levels: const { own_levels::<T>() },
        })
    }
}

struct Migration {
    nodes: Vec<Node<'static>>,
    plan: Plan,
}
impl Migration {
    fn new(
        budget: &Budget,
        current: Current<'_>,
        shape: &str,
        bytes: usize,
        name: Name<'_>,
    ) -> Result<Self, PakError> {
        let (new, types) = (&current.nodes, &current.types);
        let node_memory = new
            .iter()
            .map(|node| PLAN_MEMORY + node.variants.len() * CASE_MEMORY);
        let plan_memory = PLACES_MEMORY + node_memory.sum::<usize>();
        let limit = memory_budget(bytes).saturating_add(plan_memory as u64);
        let _restore = budget.start(limit, current.levels)?;
        let _planning = Planning {
            budget,
            before: budget.remaining.get(),
        };
        let old = shape::parse(shape, budget)?;
        let other_type = match name {
            Name::Any(_) => None,
            Name::Same => {
                same_name(&old, new, types)?;
                match namesake(&old, new, types) {
                    // Otherwise an unrelated file can load as all defaults and get overwritten.
                    Some((0, error)) => return Err(error),
                    Some((_, error)) => Some(error),
                    None => None,
                }
            }
        };

        let plan = Planner::new(&old, new, types, budget).run(0, 0, name.prefix())?;
        if let Some(error) = plan.incompatibility(budget)? {
            return Err(other_type.unwrap_or(error));
        }

        Ok(Self {
            nodes: old.into_iter().map(Node::without_text).collect(),
            plan,
        })
    }

    fn for_resets<T: Pak>(budget: &Budget, name: &str) -> Result<Option<Self>, PakError> {
        let now = crate::shape::<T>();
        let new = Current::of::<T>(&now)?;
        if !new.types.has_resets() {
            return Ok(None);
        }

        Self::new(budget, new, &now, now.len(), Name::Any(name)).map(Some)
    }

    fn convert<T: Pak>(
        &self,
        budget: &Budget,
        bytes: &[u8],
        check_fields: bool,
    ) -> Result<ConvertedRow, PakError> {
        let converted = self.convert_row(
            budget,
            const { own_levels::<T>() },
            T::MAX_BYTES,
            bytes,
            check_fields,
        );
        #[cfg(feature = "zeroize")]
        if converted
            .as_ref()
            .map_or(true, |converted| converted.writer.bytes.is_secret())
        {
            budget.record_secret(bytes);
        }

        let converted = converted?;
        let max = T::message_max_in(&converted.writer.bytes);
        budget.whole(bytes.len(), max.bytes)?;
        Ok(converted)
    }

    fn read<T: Pak>(
        &self,
        budget: &Budget,
        converted: &ConvertedRow,
        limit: u64,
    ) -> Result<T, PakError> {
        let limit = limit.saturating_add(converted.added as u64);
        let read = |limit| budget.decode_converted(&converted.writer.bytes, limit);
        retry_skipped_fields(
            budget,
            read(limit),
            || Ok(self.plan.skips),
            |more| read(limit.saturating_add(more)),
        )
    }

    fn convert_row(
        &self,
        budget: &Budget,
        levels: usize,
        max: usize,
        bytes: &[u8],
        check_fields: bool,
    ) -> Result<ConvertedRow, PakError> {
        let _restore = budget.start(memory_budget(bytes.len()), levels)?;
        budget.whole(bytes.len(), max)?;
        let depth = budget.depth.get();
        let mut reader = Reader {
            rest: bytes,
            total: bytes.len(),
            budget,
            depth,
            secret: budget.in_secret(),
            limits: None,
        };
        let mut convert = Convert {
            nodes: &self.nodes,
            plan: &self.plan,
            budget,
            writer: Writer {
                effort: Effort::Rows,
                ..Writer::inside(0)
            },
            depth,
            calls: depth * CALLS,
            tables: 0,
            owed: 0,
            added: 0,
            packs: false,
            check_fields,
            moves: Vec::new(),
            seen: Vec::new(),
            change_ids: Vec::new(),
            resets: 0,
            needs_reset: false,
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
        let remaining = &self.budget.remaining;
        remaining.set(self.before - (self.before - remaining.get()) / 16);
    }
}

fn same_name(old: &[Node<'_>], new: &[Node<'_>], types: &Types) -> Result<(), PakError> {
    let (was, now) = outermost(old, new);
    let (before, after) = (&old[was], &new[now]);
    let is_same = match (before.is_derived(), after.is_derived()) {
        (true, true) => before.name() == after.name() || types.has_type_alias(now, before.name()),
        (false, false) => discriminant(&before.form) == discriminant(&after.form),
        (false, true) => after.can_name_tuple(before),
        (true, false) => before.can_name_tuple(after),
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

fn namesake(old: &[Node<'_>], new: &[Node<'_>], types: &Types) -> Option<(usize, PakError)> {
    let (was, now) = outermost(old, new);
    let (before, after) = (&old[was], &new[now]);
    if before.form != after.form || !before.is_derived() || !after.is_derived() {
        return None;
    }

    let [old_names, new_names] = [before, after].map(Node::names);
    if old_names
        .iter()
        .any(|name| name.starts_with(|letter: char| letter.is_ascii_digit()))
    {
        return None;
    }

    let shared = old_names
        .iter()
        .filter(|name| new_names.contains(name) || types.has_member_alias(now, name))
        .count();
    if shared * 2 >= old_names.len().min(new_names.len()) {
        return None;
    }

    let listed = |node: &Node<'_>, names: &[&str]| {
        let few = names[..names.len().min(4)].join(", ");
        let more = if names.len() > 4 { ", .." } else { "" };
        format!("{} {{ {few}{more} }}", node.name())
    };
    let other = PakReason::OtherType {
        saved: listed(before, &old_names),
        wanted: listed(after, &new_names),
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
    for _ in 0..old.len() + new.len() {
        let (before, after) = (&old[was], &new[now]);
        let (old_item, new_item) = match (before.form, after.form) {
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
        let Some(next) = old_item.zip(new_item) else {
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
    let ty = core::any::TypeId::of::<T>();
    #[cfg(feature = "std")]
    if let Some(migration) = known::get(ty, packed) {
        // A cached shape still counts against the outer message's memory budget.
        if !budget.is_outermost() {
            unpack(budget, packed)?;
        }
        return read(migration.as_deref(), budget, "", bytes);
    }

    let shape = unpack(budget, packed)?;
    let migration = plan_migration::<T>(budget, &shape, packed.len(), Name::Same);
    #[cfg(feature = "zeroize")]
    if migration.is_err() && shape.contains("secret") {
        budget.record_secret(bytes);
    }
    let migration = migration?;
    #[cfg(feature = "std")]
    known::keep(ty, packed, shape.len(), &migration);
    read(migration.as_deref(), budget, "", bytes)
}

/// Prepares a conversion from the saved [`shape`](crate::shape()) to `T`. Call [`OldShape::decode`] on each row.
/// You can share the result across threads.
///
/// Same rules as [`load`](crate::load()), except you can rename the outermost struct or enum without `was`.
/// A row that uses a removed variant can fail later in `decode`.
///
/// `name` prefixes changes and errors. Pass `"settings"` for changes like `settings.zoom was reset`.
#[track_caller]
pub fn old_shape<T: Pak>(name: &str, shape: &str) -> Result<OldShape<T>, (PakError, String)> {
    let result = Budget::with(|budget| {
        if is_shape(name) {
            return Err(PakError::new(MIXED_UP));
        }

        let migration = plan_migration::<T>(budget, shape, shape.len(), Name::Any(name))?;
        let _restore = budget.start(memory_budget(shape.len()), 0)?;
        let nodes = shape::parse(shape.trim_end(), budget)?;
        Ok(OldShape {
            is_current: migration
                .as_ref()
                .is_none_or(|migration| migration.plan.same_bytes),
            migration,
            variants: variants(&nodes),
            name: name.to_owned(),
            type_name: type_name::<T>(),
            convert: convert::<T>,
            ty: PhantomData,
        })
    });
    match result {
        Ok(old) => Ok(old),
        Err(mut error) => {
            if !error.path.is_empty() || !error.is_rejection() {
                error.0.prefix = Some(name.to_owned());
            }
            Err(error.reported("old_shape", type_name::<T>()))
        }
    }
}

const MIXED_UP: &str = "expected the name first and the shape second, swap them";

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

/// Shows what would change or fail to load as `T` and how to fix it, without reading any rows.
/// A panic in a default includes the field name. [`assert_shape`](crate::assert_shape()) includes
/// the report in the diff.
#[cfg(feature = "std")]
pub fn compare_shape<T: Encode>(name: &str, shape: &str) -> String {
    match is_shape(name) {
        true => format!("{MIXED_UP}\n"),
        false => comparison_report(
            shape,
            Name::Any(name),
            &crate::shape::<T>(),
            Hook::all_sent::<T>,
        ),
    }
}

#[cfg(feature = "std")]
fn lower_limits(
    old: &[Node<'_>],
    new: &[Node<'_>],
    was: usize,
    now: usize,
    lower: &mut Vec<String>,
) {
    let (before, after) = (&old[was], &new[now]);
    if before.has_messages() && after.has_messages() {
        for (before, after) in before.parts().iter().zip(after.parts()) {
            lower_limits(old, new, before.node, after.node, lower);
        }
        return;
    }

    if !after.has_length() && after.max_len < before.max_len {
        lower.push(format!("{} {}", after.max_len, crate::WHOLE));
    }
    if after.max_items < before.max_items {
        lower.push(format!("{} {}", after.max_items, crate::ITEMS));
    }
}

#[cfg(feature = "std")]
pub fn compare_file<T: Encode>(shape: &str) -> String {
    comparison_report(shape, Name::Same, &crate::shape::<T>(), Hook::all_sent::<T>)
}

#[cfg(feature = "std")]
fn comparison_report(
    shape: &str,
    name: Name<'_>,
    now: &str,
    hooks: fn(&mut Vec<Node<'_>>) -> Option<Types>,
) -> String {
    let (compatible, incompatible) = match name {
        Name::Any(_) => ("What's saved can be read", "What's saved can't be read"),
        Name::Same => (
            "Old files can still be read",
            "Old files can't be read anymore",
        ),
    };
    let found = Budget::with(|budget| {
        let _restore = budget.start(u64::MAX, 0)?;
        let mut new = shape::parse_current(now)?;
        let old = shape::parse(shape.trim_end(), budget)?;
        let Some(types) = hooks(&mut new) else {
            return Ok(None);
        };
        let plan = Planner::new(&old, &new, &types, budget).run(0, 0, name.prefix())?;
        let found = plan.find_problems(budget)?;

        let mut hints = String::new();
        for rename in &plan.renames {
            let (was, now) = rename.nodes;
            let moved = Planner::new(&old, &new, &types, budget).run(was, now, "")?;
            if moved.in_types(&moved.find_problems(budget)?).is_empty() {
                let _ = writeln!(
                    hints,
                    "{} only appears in the saved data and {} only in the current type. For a rename, mark the new field `#[pak(was = \"{}\")]`",
                    plan.changes[rename.removed].path, plan.changes[rename.new].path, rename.was
                );
            }
        }
        if name == Name::Same && same_name(&old, &new, &types).is_err() {
            let (was, now) = outermost(&old, &new);
            let (was, now) = (&old[was], &new[now]);
            if was.is_derived() && now.is_derived() {
                let (was, now) = (was.name(), now.name());
                let _ = writeln!(
                    hints,
                    "`load` treats {now} as a different type. For a rename, put `#[pak(was = \"{was}\")]` on {now}"
                );
            }
        }

        if name == Name::Same
            && let Some((0, _)) = namesake(&old, &new, &types)
        {
            hints.push_str("`load` treats the file as a different type because no field or variant names match. Mark renamed fields and variants with `#[pak(was = \"..\")]`\n");
        }

        let mut lower = Vec::new();
        lower_limits(&old, &new, 0, 0, &mut lower);
        Ok(Some((plan, found, hints, lower)))
    });
    let (plan, found, mut hints, lower) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return String::new(),
        Err(error) => {
            let error: PakError = error;
            return format!("{incompatible}, {}\n", reason(&error));
        }
    };

    for error in &plan.default_errors {
        let _ = writeln!(hints, "{error}");
    }
    for &index in found.problems.keys() {
        let problem = &plan.problems[index];
        if problem.when == When::Variant {
            let _ = writeln!(
                hints,
                "{} isn't in your type{}",
                problem.field, problem.hint
            );
        }
    }

    let type_errors = plan.in_types(&found);
    if !type_errors.is_empty() {
        let mut text = format!("{incompatible}\n");
        let (lines, fixes) = format_problems(&type_errors);
        for line in lines {
            let _ = writeln!(text, "  {line}");
        }
        for fix in fixes {
            let _ = writeln!(text, "{fix}");
        }
        return text + &hints;
    }

    let mut text = String::from(compatible);
    let mut without = Vec::new();
    for &(change, problem) in &found.dropped {
        let path = plan.changes[change].path.to_string();
        match problem {
            None => without.push(path),
            Some(_) if found.dropped.contains(&(change, None)) => {}
            Some(problem) => {
                let when = plan.problems[problem].when(&path);
                without.push(format!("{path} when {when}"));
            }
        }
    }
    if !without.is_empty() {
        let _ = write!(text, ", without {}", without.join(", "));
    }

    let problems = found
        .problems
        .keys()
        .map(|&index| plan.problems[index].in_file());
    let collisions = plan.collisions.iter().map(|collision| {
        format!(
            "two {} in {} that become identical after removing {}",
            collision.what, collision.path, collision.without
        )
    });
    let lower = lower.iter().map(|max| format!("more than {max}"));
    let conditions: Vec<_> = problems.chain(collisions).chain(lower).collect();
    match conditions.as_slice() {
        [] => text.push('\n'),
        [condition] => {
            let _ = writeln!(text, ", but not one with {condition}");
        }
        conditions => {
            text.push_str(", but not one with\n");
            for condition in conditions {
                let _ = writeln!(text, "  {condition}");
            }
        }
    }
    text + &hints
}
