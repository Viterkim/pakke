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

/// Shows which bytes belong to which field of `T`, even when [`decode`](crate::decode())
/// fails. You get as far as pakke could read and the offset where it got stuck.
///
/// A wrong enum tag could make a password look like a username, so when a variant has a secret
/// the text and lists in the other ones are hidden too. A broken message with a secret only
/// shows names, offsets and the reason.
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
                let read = || schema::read::<T>(&mut reader);
                let result = budget.limited::<T, _>(bytes.len(), read);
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

enum Stop {
    Stuck(PakError),
    Passed,
}
impl From<PakError> for Stop {
    fn from(error: PakError) -> Self {
        Self::Stuck(error)
    }
}

/// Decode opens all the columns of a table before it reads the long ones, so a mistake in a long one
/// only counts when the rest of the table opens.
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
    secret: bool,
    snapshot: bool,
    notes: Notes,
    cover: Cover,
    /// In order and never touching each other, `byte` does a binary search in here.
    stars: Vec<Range<usize>>,
    path: String,
    row: usize,
    output: String,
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
        PakReason::Empty => "an empty file".into(),
        PakReason::NotSaved { start } => format!("not a file from save, it starts with {start}"),
        PakReason::CutOff { bytes, all: None } => format!("cut off after {bytes} bytes"),
        PakReason::CutOff {
            bytes,
            all: Some(all),
        } => format!("cut off after {bytes} of {all} bytes"),
        PakReason::OtherType { saved, wanted } => {
            format!("there's a {saved} in the file and no {wanted}")
        }
        PakReason::NoFile { path } => format!("there's no {path}"),
        PakReason::File { path, msg, error } => format!("couldn't {msg} {path}, {error}"),
        PakReason::NotFlushed { path, error } => {
            format!("{path} is saved, but a power cut can still undo that, {error}")
        }
        PakReason::OldCache { wanted } => format!("{wanted} has changed since this was cached"),
        PakReason::OtherFormat { format } => {
            format!("it's from another pakke with format {format}")
        }
        PakReason::UnsaidSecret { msg } => msg.to_string(),
        PakReason::Invalid { msg, got: None } => msg.to_string(),
        PakReason::Invalid {
            msg,
            got: Some(got),
        } => format!("{msg}, got {got}"),
        PakReason::Broken => {
            "something in the file has changed since it was saved, a flipped bit or a bad copy"
                .into()
        }
        PakReason::TypeChanged { error } | PakReason::ValueRefused { error } => error.to_string(),
    }
}
