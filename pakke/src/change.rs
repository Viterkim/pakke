use alloc::{string::String, vec::Vec};
use core::fmt::{Debug, Display, Formatter, Result as FmtResult};

/// Something that isn't the same in the file and in your type. You only get what's really in this file, so a variant
/// you removed isn't in here when nobody used it.
///
/// It doesn't say which of the two is older, an old program can also open a newer file.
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
                write!(f, "{path} is only in your type, so it got its default")
            }
            PakChangeKind::Unknown => write!(f, "{path} is only in what's saved"),
            PakChangeKind::Reset => write!(f, "{path} was reset"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PakChangeKind {
    /// Your type has this field and the file doesn't, so it got its default.
    Missing,
    /// The file has it and your type doesn't. An unknown variant became the enum's default.
    Unknown,
    /// What the file has doesn't fit your type, so `#[pak(reset)]` gave it the default.
    Reset,
}

/// Where a field or a variant is, it prints like `Save.theme::Neon`.
///
/// Items in a list or an `Option` have no name, so all the notes in `Save.notes` have the path `Save.notes.title`. With
/// a type in more than 10,000 places it can also start there, like `Note.title`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PakPath {
    /// The outermost type with a name.
    pub ty: String,
    pub steps: Vec<PakStep>,
}
impl PakPath {
    pub(super) fn read(text: &str) -> Self {
        Self::read_in("", text)
    }

    pub(super) fn read_in(name: &str, text: &str) -> Self {
        // A type in more than 10,000 places starts its own path, without the outer name.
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
    /// Also the index in a tuple like `0`, and the `key` or `value` of a map.
    Field(String),
    Variant(String),
}
