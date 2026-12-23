use crate::{PakError, Writer};
use core::ops::Range;

/// Where a type writes the fields that aren't in the old bytes.
pub struct Defaults<'a> {
    pub(super) writer: &'a mut Writer,
    pub(super) variant: usize,
    /// The ones it has to write, and where their bytes ended up.
    pub(super) fields: &'a mut [(usize, Range<usize>)],
    /// The one with a default that can't be written.
    pub(super) failed: Option<usize>,
}
impl Defaults<'_> {
    /// An enum with a default, that one takes the place of the whole value.
    pub const WHOLE: (usize, usize) = (usize::MAX, 0);
    /// In the place of a field for what a variant was called.
    pub const VARIANT: usize = usize::MAX;

    /// If one of these is still to do.
    pub fn wants(&self, variant: usize, fields: &[usize]) -> bool {
        self.variant == variant && self.fields.iter().any(|(field, _)| fields.contains(field))
    }

    pub fn put_whole(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        match self.variant == Self::WHOLE.0 {
            true => put(self.writer),
            false => Ok(()),
        }
    }

    pub fn put(
        &mut self,
        field: usize,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        for (index, bytes) in &mut *self.fields {
            if *index == field {
                let start = self.writer.bytes.len();
                self.failed = Some(field);
                put(self.writer)?;
                self.failed = None;
                *bytes = start..self.writer.bytes.len();
                return Ok(());
            }
        }
        Ok(())
    }
}
