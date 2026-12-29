use alloc::{boxed::Box, string::String, vec::Vec};
use core::{
    any::type_name,
    error::Error,
    fmt::{Debug, Display, Formatter, Result as FmtResult},
    ops::Deref,
};
use er::*;

use super::Encode;

const UNNAMED: [&str; 3] = ["list", "tuple", "map"];
const TOO_LONG: &str = "a list or text in here is too long for a table";

/// [`encode`](crate::encode()) and [`decode`](crate::decode()) return `(PakError, String)` on failure. Match on
/// `error.reason` and print the report to see the field and the line in your code.
pub struct PakError(pub Box<PakFailure>);
impl PakError {
    /// Reject a value with your own error or a message like `PakError::new("over 100%")`.
    ///
    /// For an `(error, report)` pair use `?` or `.into()`, that keeps the report.
    #[cold]
    pub fn new(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::refused(error.into(), None)
    }

    #[cold]
    pub(super) fn type_changed(reason: String) -> Self {
        PakReason::TypeChanged {
            error: reason.into(),
        }
        .into()
    }

    pub(super) fn is_rejection(&self) -> bool {
        matches!(
            self.reason,
            PakReason::TypeChanged { .. }
                | PakReason::ValueRefused { .. }
                | PakReason::MaxLen { .. }
                | PakReason::MessageTooLong { .. }
        )
    }

    #[cold]
    pub(super) fn refused(error: Box<dyn Error + Send + Sync>, report: Option<String>) -> Self {
        let mut error = match error.downcast::<Self>() {
            Ok(error) => *error,
            Err(error) => match error.downcast::<PakReason>() {
                Ok(reason) => (*reason).into(),
                Err(error) => PakReason::ValueRefused { error }.into(),
            },
        };

        if let Some(report) = report {
            error.0.report = Some(Report(report));
        }
        error
    }

    #[cold]
    pub(super) fn invalid(msg: &'static str, got: Option<u64>) -> Self {
        PakReason::Invalid { msg, got }.into()
    }

    #[doc(hidden)]
    #[cold]
    pub fn in_field(mut self, ty: &'static str, name: &'static str) -> Self {
        self.0.path.insert(0, PakField { ty, name });
        self
    }

    #[cold]
    pub(super) fn in_item<Row: Encode>(self) -> Self {
        let is_named = matches!(self.path.first(), Some(field) if !UNNAMED.contains(&field.ty));
        let is_max = matches!(self.reason, PakReason::MaxLen { .. });
        if is_named || !is_max || Row::PLACE.is_row() {
            return self;
        }
        self.in_field("list", "item")
    }

    #[doc(hidden)]
    #[cold]
    pub fn empty_enum<T>() -> Self {
        Self::invalid("a type without values", None).in_field(type_name::<T>(), "tag")
    }

    #[doc(hidden)]
    #[cold]
    pub fn variant<T>(tag: usize) -> Self {
        Self::invalid("unknown variant", Some(tag as u64)).in_field(type_name::<T>(), "tag")
    }

    #[cold]
    pub(super) fn too_long() -> Self {
        Self::invalid(TOO_LONG, None)
    }

    pub(super) fn is_over(&self) -> bool {
        matches!(self.reason, PakReason::MessageTooLong { .. })
    }

    pub(super) fn is_too_long(&self) -> bool {
        matches!(self.reason, PakReason::Invalid { msg: TOO_LONG, .. })
    }

    #[cold]
    #[track_caller]
    pub(super) fn reported(mut self, operation: &'static str, ty: &'static str) -> (Self, String) {
        let cause = match self.0.report.take() {
            Some(Report(report)) => report,
            None => self.0.reason.er_report(),
        };
        let codec = CodecErr {
            operation,
            ty,
            field: self.0.field(),
        };

        let (_, report) = er_new!(codec, [ErBranch::new(cause)]).er_split();
        (self, report)
    }
}
impl Deref for PakError {
    type Target = PakFailure;

    fn deref(&self) -> &PakFailure {
        &self.0
    }
}
impl Display for PakError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        if let Some(field) = self.field() {
            write!(f, "{field}: ")?;
        }

        Display::fmt(&self.reason, f)
    }
}
impl Debug for PakError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(self, f)
    }
}
impl Error for PakError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match &self.report {
            Some(report) => Some(report),
            None => self.reason.source(),
        }
    }
}
impl<E: Error + Send + Sync + 'static> From<(E, String)> for PakError {
    #[cold]
    fn from((error, report): (E, String)) -> Self {
        Self::refused(Box::new(error), Some(report))
    }
}
impl From<core::num::TryFromIntError> for PakError {
    #[cold]
    fn from(_: core::num::TryFromIntError) -> Self {
        Self::invalid("number out of range", None)
    }
}
impl From<core::convert::Infallible> for PakError {
    fn from(error: core::convert::Infallible) -> Self {
        match error {}
    }
}
impl From<core::str::Utf8Error> for PakError {
    #[cold]
    fn from(error: core::str::Utf8Error) -> Self {
        Self::invalid(
            "text stops being UTF8 at this byte",
            Some(error.valid_up_to() as u64),
        )
    }
}
impl From<PakReason> for PakError {
    #[cold]
    fn from(reason: PakReason) -> Self {
        Self(Box::new(PakFailure {
            reason,
            path: Vec::new(),
            prefix: None,
            report: None,
        }))
    }
}

/// Access these fields directly on [`PakError`], like `error.reason`.
pub struct PakFailure {
    pub reason: PakReason,
    /// From the outermost field to the one that failed.
    pub path: Vec<PakField>,
    pub(super) prefix: Option<String>,
    pub(super) report: Option<Report>,
}
impl PakFailure {
    /// The path as text, like `Room.players.name`.
    pub fn field(&self) -> Option<String> {
        let mut text = match &self.prefix {
            Some(prefix) => prefix.clone(),
            None => {
                let first = self.path.first()?;
                let ty = first.ty.split('<').next().unwrap_or(first.ty);
                String::from(ty.rsplit(':').next().unwrap_or(ty))
            }
        };

        for field in &self.path {
            text.push('.');
            text.push_str(field.name);
        }
        Some(text)
    }
}

pub struct Report(pub String);
impl Display for Report {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str(&self.0)
    }
}
impl Debug for Report {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(self, f)
    }
}
impl Error for Report {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PakField {
    /// The enclosing type. Derived types use [`type_name`], containers use names like `list`, `tuple` and `map`.
    pub ty: &'static str,
    pub name: &'static str,
}

#[derive(Er)]
#[er(no_new)]
pub enum PakReason {
    /// Over a field's `max_len` (bytes of text or items in a list), the message's `max_items`
    /// or the capacity of an `ArrayVec` or `ArrayString`. Also used for the file size limit in `load_file`.
    MaxLen {
        count: usize,
        max: usize,
        unit: &'static str,
    },
    /// Over the `max_len` on the whole message. This can happen when every field fits.
    MessageTooLong {
        max: usize,
    },
    /// Large types can count for several levels.
    TooDeep {
        max: usize,
    },
    /// The [decode budget](crate::decode()) depends on the message size.
    TooMuchMemory {
        max: usize,
    },
    /// Allocation failed within the memory budget.
    Allocation {
        count: usize,
        #[er(source)]
        error: alloc::collections::TryReserveError,
    },
    /// Ran out of bytes, possibly because of a bogus length.
    Truncated,
    /// Check that the sender and receiver agree on the type.
    Invalid {
        msg: &'static str,
        got: Option<u64>,
    },
    /// Your `impl Encode` needs `type Bytes = PakSecretBytes`, even if you only measured the secret with
    /// `encoded_len`.
    UnsaidSecret {
        msg: &'static str,
    },
    NoFile {
        path: String,
    },
    File {
        path: String,
        msg: &'static str,
        #[er(source)]
        error: Box<dyn Error + Send + Sync>,
    },
    /// The new file is in place but flushing the directory failed. After a power cut you could have the old file
    /// again, or no file on the first save.
    NotFlushed {
        path: String,
        #[er(source)]
        error: Box<dyn Error + Send + Sync>,
    },
    Empty,
    /// Missing the [`save`](crate::save()) header. `start` has up to 8 bytes as characters, or an empty string if
    /// your type contains a secret.
    NotSaved {
        start: String,
    },
    /// Incomplete file. `all` is the expected size in bytes, or `None` if even the length is incomplete.
    CutOff {
        bytes: usize,
        all: Option<usize>,
    },
    /// Invalid length, bad checksum or extra bytes after the file.
    Broken,
    /// After a rename put `#[pak(was = "OldName")]` on the type. When both types have the same name,
    /// the error lists a few fields like `Save { name, volume }`. Check for renames missing a `was`.
    OtherType {
        saved: String,
        wanted: String,
    },
    /// The type changed since [`save_cache`](crate::save_cache()) wrote the file. Rebuild the cache.
    OldCache {
        wanted: String,
    },
    OtherFormat {
        format: usize,
    },
    /// Your type can't read this version of the file. See `error` for the field.
    TypeChanged {
        #[er(source)]
        error: Box<dyn Error + Send + Sync>,
    },
    /// A `check`, `TryFrom`, `FromStr` or your own [`Pak`](trait@crate::Pak) impl rejected the value.
    ValueRefused {
        #[er(source)]
        error: Box<dyn Error + Send + Sync>,
    },
}

#[derive(Er)]
struct CodecErr {
    operation: &'static str,
    ty: &'static str,
    field: Option<String>,
}
