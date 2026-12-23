mod columns;
mod note;
mod plain;
mod print;
mod schema;
mod show;

use crate::{Encode, Pak, PakError, PakReason, Reader, memory_budget, own_levels, types::Budget};
use note::Notes;
use schema::{Cover, Schema, Schemas};
use std::ops::Range;

/// Shows which bytes of `value` belong to which field.
#[track_caller]
pub fn explain<T: Encode>(value: &T) -> Result<String, (PakError, String)> {
    render(value, false)
}

#[track_caller]
pub fn render<T: Encode>(value: &T, snapshot: bool) -> Result<String, (PakError, String)> {
    let (bytes, notes) = note::encode(value)?;
    #[cfg(feature = "zeroize")]
    let bytes = zeroize::Zeroizing::new(bytes);

    let levels = const { own_levels::<T>() };
    Ok(Budget::with(|budget| {
        walk(budget, &bytes, levels, Schema::sent::<T>(), |trace| {
            trace.notes = notes;
            trace.snapshot = snapshot;
        })
    }))
}

/// Shows which bytes belong to which field of `T`, as far as it can read them and where it got stuck.
///
/// These can come from anywhere, so when an enum has a `#[pak(secret)]` in one variant the text and the lists in the
/// others stay hidden. With a wrong tag the secret would be in there. When the message is broken and `T` has a secret
/// you only get the names, the places and the reason.
pub fn explain_bytes<T: Pak>(bytes: &[u8]) -> String {
    let levels = const { own_levels::<T>() };
    Budget::with(|budget| {
        let refusal = Refusal::of::<T>(budget, bytes);
        walk(budget, bytes, levels, Schema::of::<T>(), |trace| {
            trace.refusal = refusal;
        })
    })
}

fn walk(
    budget: &Budget,
    bytes: &[u8],
    levels: usize,
    root: Schema,
    prepare: impl FnOnce(&mut Trace<'_>),
) -> String {
    let started = budget.start(memory_budget(bytes.len()), levels);
    let mut trace = Trace {
        secret: false,
        reader: Reader {
            rest: bytes,
            total: bytes.len(),
            budget,
            depth: budget.depth.get(),
            secret: false,
        },
        bytes,
        schemas: Schemas::new(),
        refusal: None,
        snapshot: false,
        notes: Notes::default(),
        cover: Cover::Nothing,
        stars: Vec::new(),
        path: String::new(),
        row: 0,
        output: String::new(),
        passed: None,
        suspect: None,
        label: String::new(),
        expected: String::new(),
        start: 0,
        indent: 0,
        table: false,
        hidden: false,
        shortened: false,
    };
    prepare(&mut trace);
    if cfg!(feature = "zeroize") {
        trace.secret = root.may_hide(&mut trace.schemas);
        // Whatever broke it can have moved the secret to any of the fields.
        if trace.refusal.is_some() && root.hides(&mut trace.schemas) {
            trace.cover = Cover::All;
        }
    }

    let result = match started {
        Ok(_restore) => trace.message(&root),
        Err(error) => Err(error.into()),
    };
    trace.finish(result);
    trace.output
}

/// What decode said about the message. The walk after it only prints, so it doesn't have to know
/// about `max_len`, conversions or anything else that can turn a value down.
struct Refusal {
    error: PakError,
    reason: String,
    at: usize,
}
impl Refusal {
    fn of<T: Pak>(budget: &Budget, bytes: &[u8]) -> Option<Self> {
        let mut at = 0;
        let result = budget
            .start(memory_budget(bytes.len()), const { own_levels::<T>() })
            .and_then(|_restore| {
                let mut reader = Reader {
                    rest: bytes,
                    total: bytes.len(),
                    budget,
                    depth: budget.depth.get(),
                    secret: false,
                };
                let result = schema::read::<T>(&mut reader);
                at = reader.position();

                result?;
                budget.padding(&reader)
            });

        let error = result.err()?;
        Some(Self {
            reason: reason(&error),
            error,
            at,
        })
    }
}

/// Why the walk ended early.
enum Stop {
    /// It can't read the next thing.
    Stuck(PakError),
    /// It can, but decode didn't get this far.
    Passed,
}
impl From<PakError> for Stop {
    fn from(error: PakError) -> Self {
        Self::Stuck(error)
    }
}

/// Decode opens all the columns of a table before it reads the long ones. One of those with the
/// right mistake in it did it when the rest of the table opens, otherwise it's a later one.
struct Suspect {
    error: PakError,
    path: String,
    expected: String,
    start: usize,
    output: usize,
}

struct Trace<'a> {
    reader: Reader<'a>,
    bytes: &'a [u8],
    schemas: Schemas,
    refusal: Option<Refusal>,
    /// There can be a secret in what we didn't get to.
    secret: bool,
    snapshot: bool,
    /// For a value we just wrote ourselves.
    notes: Notes,
    cover: Cover,
    /// Bytes from secrets, in order and never touching each other.
    stars: Vec<Range<usize>>,
    path: String,
    /// Where the path of a row in the table starts.
    row: usize,
    output: String,
    /// How long the output was when we came to the end of what decode read.
    passed: Option<usize>,
    suspect: Option<Suspect>,
    label: String,
    expected: String,
    start: usize,
    indent: usize,
    table: bool,
    hidden: bool,
    shortened: bool,
}

pub fn reason(error: &PakError) -> String {
    match &error.reason {
        PakReason::MaxLen { count, max, unit } => format!("{count} {unit}, max {max}"),
        PakReason::TooDeep { max } => format!("deeper than {max} levels"),
        PakReason::TooMuchMemory { max } => format!("over {max} bytes of memory"),
        PakReason::Allocation { error, .. } => error.to_string(),
        PakReason::Truncated => "truncated".into(),
        PakReason::Invalid { msg, got: None } => msg.to_string(),
        PakReason::Invalid {
            msg,
            got: Some(got),
        } => format!("{msg}, got {got}"),
        PakReason::Refused { error } => error.to_string(),
    }
}
