use crate::{PakError, Writer};
use core::ops::Range;

pub struct Defaults<'a> {
    pub(super) writer: &'a mut Writer,
    pub(super) variant: usize,
    pub(super) fields: &'a mut [(usize, Range<usize>)],
    pub(super) failed: Option<usize>,
}
impl Defaults<'_> {
    pub const WHOLE: (usize, usize) = (usize::MAX, 0);
    pub const VARIANT: usize = usize::MAX;

    pub fn wants(&self, variant: usize, fields: &[usize]) -> bool {
        self.variant == variant && self.fields.iter().any(|(field, _)| fields.contains(field))
    }

    pub fn put_whole(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        if self.variant == Self::WHOLE.0 {
            put(self.writer)?;
        }
        Ok(())
    }

    pub fn put(
        &mut self,
        field: usize,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let Some((_, bytes)) = self.fields.iter_mut().find(|(index, _)| *index == field) else {
            return Ok(());
        };

        let start = self.writer.bytes.len();
        self.failed = Some(field);
        put(self.writer)?;
        self.failed = None;
        *bytes = start..self.writer.bytes.len();
        Ok(())
    }
}
