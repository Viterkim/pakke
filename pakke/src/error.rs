use alloc::{boxed::Box, string::String, vec::Vec};
use core::{
    any::type_name,
    error::Error,
    fmt::{Debug, Display, Formatter, Result as FmtResult},
    ops::Deref,
};
use er::*;

const TOO_LONG: &str = "a list or text in here is too long for a table";

/// [`encode`](crate::encode()) and [`decode`](crate::decode()) give you this next to a report. Match on `error.reason`,
/// and log the report to see the field and the line in your code.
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
    pub(super) fn type_changed(why: String) -> Self {
        PakReason::TypeChanged { error: why.into() }.into()
    }

    pub(super) fn said_no(&self) -> bool {
        matches!(
            self.reason,
            PakReason::TypeChanged { .. } | PakReason::ValueRefused { .. }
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

    /// `encode_with` looks for this one and writes the message again without tables.
    #[cold]
    pub(super) fn too_long() -> Self {
        Self::invalid(TOO_LONG, None)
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
            called: None,
            report: None,
        }))
    }
}

/// What's in a [`PakError`], you can read these straight off it.
pub struct PakFailure {
    pub reason: PakReason,
    /// The fields on the way to the one that failed, starting at the message.
    pub path: Vec<PakField>,
    pub(super) called: Option<String>,
    pub(super) report: Option<Report>,
}
impl PakFailure {
    /// The path as text, like `Room.players.name`.
    pub fn field(&self) -> Option<String> {
        let mut text = match &self.called {
            Some(called) => called.clone(),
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
    /// The type the field is in, from [`type_name`].
    pub ty: &'static str,
    pub name: &'static str,
}

/// Why pakke refused a message. Bad bytes are mostly [`Invalid`](Self::Invalid),
/// ones that stop early are [`Truncated`](Self::Truncated).
#[derive(Er)]
#[er(no_new)]
pub enum PakReason {
    /// Over a `max_len`, the `max_items` of the message or the capacity of an `ArrayVec` or `ArrayString`, on the way
    /// out or back in. `max_len` counts bytes for text, elements for lists and encoded bytes for a whole message.
    MaxLen {
        count: usize,
        max: usize,
        unit: &'static str,
    },
    /// Nested deeper than pakke goes.
    TooDeep { max: usize },
    /// Needs more memory than a message this size may use.
    TooMuchMemory { max: usize },
    /// Within the limits, but the allocator said no.
    Allocation {
        count: usize,
        #[er(source)]
        error: alloc::collections::TryReserveError,
    },
    /// The bytes stop before the value does. A garbage length looks the same, so the rest may not be coming.
    Truncated,
    /// These bytes aren't this type, so they're garbage or from another version of it.
    Invalid { msg: &'static str, got: Option<u64> },
    /// A handwritten `impl Encode` wrote a secret and says that its bytes are a `Vec<u8>`. It needs
    /// `type Bytes = PakSecretBytes`, also when it only encodes one to see how long it is.
    UnsaidSecret { msg: &'static str },
    /// There's no file with this name, like on a first start.
    NoFile { path: String },
    /// The disk said no, `msg` is what we did.
    File {
        path: String,
        msg: &'static str,
        #[er(source)]
        error: Box<dyn Error + Send + Sync>,
    },
    /// The new file is there and whole, but flushing its folder failed. A power cut can still bring the old one back, or
    /// leave you without a file when this was the first.
    NotFlushed {
        path: String,
        #[er(source)]
        error: Box<dyn Error + Send + Sync>,
    },
    /// The file is empty. A crash while somebody writes one can do that.
    Empty,
    /// [`save`](crate::save()) didn't write this. `start` is the first 8 bytes, each as a letter,
    /// or empty when there's a secret in your type.
    NotSaved { start: String },
    /// The end of the file is gone. `all` is how long it was, or `None` when there's too little left to tell.
    CutOff { bytes: usize, all: Option<usize> },
    /// The file isn't what [`save`](crate::save()) wrote, like after a flipped bit, a bad copy or with something
    /// behind the end.
    Broken,
    /// The file has another type in it. When yours only got a new name, put `#[pak(was = "OldName")]` on it.
    ///
    /// When both have the same name it says what's in them, like `Save { name, volume }`. Then it's a file from
    /// something else, or all your fields have new names and need a `was`.
    OtherType { saved: String, wanted: String },
    /// The type has changed since [`save_cache`](crate::save_cache()) wrote this, so make it again.
    OldCache { wanted: String },
    /// Written by a pakke with another format.
    OtherFormat { format: usize },
    /// The file is from another version of your type and doesn't fit this one. The text says which field it is.
    TypeChanged {
        #[er(source)]
        error: Box<dyn Error + Send + Sync>,
    },
    /// A `check`, a `TryFrom`, a `FromStr` or a handwritten [`Pak`](crate::Pak) in your type said no to the value.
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
