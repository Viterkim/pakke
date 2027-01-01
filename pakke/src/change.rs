use alloc::{string::String, vec::Vec};
use core::fmt::{Debug, Display, Formatter, Result as FmtResult};

/// A difference [`load`](crate::load()) found between the file and your type. A removed variant only
/// shows up if the file used it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PakChange {
    pub path: PakPath,
    pub kind: PakChangeKind,
}
impl Display for PakChange {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        let path = &self.path;
        match self.kind {
            PakChangeKind::Missing => {
                write!(f, "{path} is missing from the saved data. Pakke used the field's default")
            }
            PakChangeKind::Unknown => write!(f, "{path} is missing from the current type"),
            PakChangeKind::Reset => write!(f, "{path} was reset"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PakChangeKind {
    /// Filled in a missing field with its default.
    Missing,
    /// Skipped a field or replaced an unknown variant with the enum's default.
    Unknown,
    /// `#[pak(reset)]` replaced a value that no longer fit with the field's default.
    Reset,
}

/// Path to a field or variant, like `Save.theme::Neon`. Lists and `Option`s add nothing, so all
/// the titles in `Save.notes` share the path `Save.notes.title`. After 10,000 paths pakke can
/// start at a nested type like `Note.title`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PakPath {
    /// The name you passed to `old_shape`, or the first named type in the path.
    pub ty: String,
    pub steps: Vec<PakStep>,
}
impl PakPath {
    pub(super) fn read(text: &str) -> Self {
        Self::read_in("", text)
    }

    pub(super) fn read_in(name: &str, text: &str) -> Self {
        let (name, text) = match text.strip_prefix(name) {
            Some(text) => (name, text),
            None => ("", text),
        };
        let mut path = Self {
            ty: name.into(),
            steps: Vec::new(),
        };
        for (index, part) in text.split('.').enumerate() {
            let mut names = part.split("::");
            let first: String = names.next().unwrap_or_default().into();
            match index {
                0 => path.ty.push_str(&first),
                _ => path.steps.push(PakStep::Field(first)),
            }
            path.steps
                .extend(names.map(|name| PakStep::Variant(name.into())));
        }
        path
    }
}
impl Display for PakPath {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        f.write_str(&self.ty)?;
        for step in &self.steps {
            match step {
                PakStep::Field(name) => write!(f, ".{name}")?,
                PakStep::Variant(name) => write!(f, "::{name}")?,
            }
        }
        Ok(())
    }
}
impl Debug for PakPath {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        Display::fmt(self, f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PakStep {
    /// A field name, tuple index like `0`, or `key` or `value` in a map.
    Field(String),
    Variant(String),
}
