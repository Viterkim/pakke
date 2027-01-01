mod columns;
mod note;
mod plain;
mod print;
mod schema;
mod show;

use crate::{
    Encode, Pak, PakError, PakReason, Reader, WHOLE, memory_budget, own_levels, types::Budget,
};
use note::SecretRanges;
use schema::{Cover, Schema, Schemas};

/// Shows which bytes of `value` belong to which field.
#[track_caller]
pub fn explain<T: Encode>(value: &T) -> Result<String, (PakError, String)> {
    render(value, false)
}

#[track_caller]
pub fn render<T: Encode>(value: &T, snapshot: bool) -> Result<String, (PakError, String)> {
    let (bytes, encoded_secrets) = note::encode(value)?;
    #[cfg(feature = "zeroize")]
    let bytes = zeroize::Zeroizing::new(bytes);

    let levels = const { own_levels::<T>() };
    Ok(Budget::with(|budget| {
        walk(budget, &bytes, levels, Schema::sent::<T>(), |trace| {
            trace.encoded_secrets = encoded_secrets;
            trace.snapshot = snapshot;
        })
    }))
}

/// Shows which bytes belong to each field and where [`decode`](crate::decode()) failed.
///
/// It decodes the message first, so a handwritten decoder can run twice.
///
/// A bad tag can make a decoder interpret a password as a username. When a variant contains a secret,
/// pakke hides text and lists in the other variants. If decoding a type with secrets fails,
/// the output can still show tags and sizes.
pub fn explain_bytes<T: Pak>(bytes: &[u8]) -> String {
    let levels = const { own_levels::<T>() };
    Budget::with(|budget| {
        let decode_error = DecodeError::of::<T>(budget, bytes);
        walk(budget, bytes, levels, Schema::of::<T>(), |trace| {
            trace.decode_error = decode_error;
        })
    })
}

fn reader<'a>(budget: &'a Budget, bytes: &'a [u8]) -> Reader<'a> {
    Reader {
        rest: bytes,
        total: bytes.len(),
        budget,
        depth: budget.depth.get(),
        secret: false,
        limits: None,
    }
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
        reader: reader(budget, bytes),
        bytes,
        schemas: Schemas::new(),
        decode_error: None,
        may_have_secret: false,
        snapshot: false,
        encoded_secrets: SecretRanges::default(),
        cover: Cover::Nothing,
        redacted: Vec::new(),
        path: String::new(),
        row_path_start: 0,
        output: String::new(),
        output_before_error: None,
        column_error: None,
        label: String::new(),
        expected: String::new(),
        start: 0,
        indent: 0,
        table: false,
        omitted: false,
        shortened: false,
    };
    prepare(&mut trace);

    if cfg!(feature = "zeroize") {
        trace.may_have_secret = root.may_have_secret(&mut trace.schemas);
        if trace.decode_error.is_some() && root.has_secret(&mut trace.schemas) {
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

struct DecodeError {
    error: PakError,
    reason: String,
    at: usize,
}
impl DecodeError {
    fn of<T: Pak>(budget: &Budget, bytes: &[u8]) -> Option<Self> {
        let mut at = 0;
        let result = budget
            .start(memory_budget(bytes.len()), const { own_levels::<T>() })
            .and_then(|_restore| {
                let mut reader = reader(budget, bytes);
                let read = || schema::read::<T>(&mut reader);
                let result = budget.limited(bytes.len(), T::message_max_in(bytes), read);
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
    Error(PakError),
    DecodeFailed,
}
impl From<PakError> for Stop {
    fn from(error: PakError) -> Self {
        Self::Error(error)
    }
}

struct ColumnError {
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
    decode_error: Option<DecodeError>,
    may_have_secret: bool,
    snapshot: bool,
    encoded_secrets: SecretRanges,
    cover: Cover,
    // `byte` needs sorted, disjoint ranges for binary search.
    redacted: SecretRanges,
    path: String,
    row_path_start: usize,
    output: String,
    output_before_error: Option<usize>,
    column_error: Option<ColumnError>,
    label: String,
    expected: String,
    start: usize,
    indent: usize,
    table: bool,
    omitted: bool,
    shortened: bool,
}

pub fn reason(error: &PakError) -> String {
    match &error.reason {
        PakReason::MaxLen { count, max, unit } => format!("{count} {unit}, max {max}"),
        PakReason::MessageTooLong { max } => format!("over {max} {WHOLE}"),
        PakReason::TooDeep { max } => format!("deeper than {max} levels"),
        PakReason::TooMuchMemory { max } => format!("over {max} bytes of memory"),
        PakReason::Allocation { error, .. } => error.to_string(),
        PakReason::Truncated => "truncated".into(),
        PakReason::Empty => "an empty file".into(),
        PakReason::NotSaved { start } => format!("missing save header, file starts with {start}"),
        PakReason::CutOff { bytes, all: None } => format!("cut off after {bytes} bytes"),
        PakReason::CutOff {
            bytes,
            all: Some(all),
        } => format!("cut off after {bytes} of {all} bytes"),
        PakReason::OtherType { saved, wanted } => {
            format!("expected {wanted}, found {saved} in the file")
        }
        PakReason::NoFile { path } => format!("file {path} does not exist"),
        PakReason::File { path, msg, error } => format!("couldn't {msg} {path}, {error}"),
        PakReason::NotFlushed { path, error } => {
            format!("saved {path} but failed to flush the directory. A power cut could undo the save, {error}")
        }
        PakReason::OldCache { wanted } => format!("{wanted} changed since the cache was written"),
        PakReason::OtherFormat { format } => {
            format!("unsupported pakke format {format}")
        }
        PakReason::UnsaidSecret { msg } => msg.to_string(),
        PakReason::Invalid { msg, got: None } => msg.to_string(),
        PakReason::Invalid {
            msg,
            got: Some(got),
        } => format!("{msg}, got {got}"),
        PakReason::Broken => {
            "invalid file length, checksum mismatch or trailing bytes. Check for a flipped bit or a bad copy"
                .into()
        }
        PakReason::TypeChanged { error } | PakReason::ValueRefused { error } => error.to_string(),
    }
}
