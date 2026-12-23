use alloc::{boxed::Box, string::String, vec::Vec};
use core::{
    any::type_name,
    error::Error,
    fmt::{Debug, Display, Formatter, Result as FmtResult},
    ops::Deref,
};
use er::*;

const TOO_LONG: &str = "a list or text in here is too long for a table";

/// Why encoding or decoding failed. [`encode`](crate::encode()) and [`decode`](crate::decode()) give you a printed report next to it.
///
/// ```rust,ignore
/// match pakke::decode::<Vec<Player>>(&bytes) {
///     Ok(players) => players,
///     Err((err, report)) => match err.reason {
///         PakReason::MaxLen { max, .. } => return too_long(max),
///         _ => return hang_up(report),
///     },
/// }
/// ```
pub struct PakError(pub Box<PakFailure>);
impl PakError {
    /// Takes anything you can turn into a `Box<dyn Error>`, like a message or your own error.
    ///
    /// An `(error, report)` pair goes through `?` or `.into()`, so the report ends up in the one from [`encode`](crate::encode()) or [`decode`](crate::decode()).
    #[cold]
    pub fn new(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::refused(error.into(), None)
    }

    #[cold]
    pub(super) fn refused(error: Box<dyn Error + Send + Sync>, report: Option<String>) -> Self {
        let mut error = match error.downcast::<Self>() {
            Ok(error) => *error,
            Err(error) => match error.downcast::<PakReason>() {
                Ok(reason) => (*reason).into(),
                Err(error) => PakReason::Refused { error }.into(),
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

    /// The message goes again without tables when one of its rows has something this long in it.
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
        // Their report starts with their error, with the reason next to it you'd read it twice.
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
        // Their error is the first line of the report, and what was under it is only in there.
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
            report: None,
        }))
    }
}

/// What's in a [`PakError`], you can read these straight off it.
pub struct PakFailure {
    pub reason: PakReason,
    /// The fields on the way to the one that failed, starting at the message.
    pub path: Vec<PakField>,
    pub(super) report: Option<Report>,
}
impl PakFailure {
    /// The path as text, like `Room.players.name`.
    pub fn field(&self) -> Option<String> {
        let first = self.path.first()?;
        let ty = first.ty.split('<').next().unwrap_or(first.ty);
        let mut text = String::from(ty.rsplit(':').next().unwrap_or(ty));

        for field in &self.path {
            text.push('.');
            text.push_str(field.name);
        }
        Some(text)
    }
}

/// What somebody's error looked like before it got in here.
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

/// What you can do something about, all the ways bytes can be garbage are one [`Invalid`](Self::Invalid).
#[derive(Er)]
#[er(no_new)]
pub enum PakReason {
    /// Longer than the `max_len` on the field, or than the `ArrayVec` or `ArrayString` holds.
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
    /// The bytes stop before the value does. A garbage length looks the same, so it doesn't mean the rest is still coming.
    Truncated,
    /// These bytes aren't this type, so they're garbage or from another version of it.
    Invalid { msg: &'static str, got: Option<u64> },
    /// A type said no to the value, like a `FromStr`, a `TryFrom` or a handwritten `Pak`. Or the value is from an older version and too much changed for [`decode_from`](crate::decode_from()).
    Refused {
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
