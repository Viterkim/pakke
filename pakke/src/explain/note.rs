use crate::{
    Encode, Entry, Limited, Limits, Number, PakError, Sink, Slots, Writer, deeper,
    encode::{Packing, encode_through},
    levels,
    limits::part_of_rows,
    slot,
};
use std::ops::Range;

pub type SecretRanges = Vec<Range<usize>>;

#[track_caller]
pub fn encode<T: Encode>(value: &T) -> Result<(Vec<u8>, SecretRanges), (PakError, String)> {
    let mut ranges = SecretRanges::default();
    let bytes = encode_through::<T>(value.message_max(), |writer| {
        #[cfg(feature = "zeroize")]
        {
            writer.bytes.places = Some(Default::default());
        }

        let mut tracker = SecretTracker {
            writer,
            ranges: SecretRanges::default(),
        };
        value.put_in(&mut tracker)?;

        ranges = tracker.ranges;
        Ok(())
    })?;
    Ok((bytes, ranges))
}

struct SecretTracker<'a> {
    writer: &'a mut Writer,
    ranges: SecretRanges,
}
impl SecretTracker<'_> {
    fn record(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        #[cfg(feature = "zeroize")]
        let (start, before) = (self.writer.position(), self.writer.bytes.marks());
        put(self.writer)?;

        #[cfg(feature = "zeroize")]
        {
            let after = self.writer.bytes.marks();
            if after.secrets - before.secrets != after.known - before.known {
                self.ranges.push(start..self.writer.position());
            } else if let Some(places) = &self.writer.bytes.places {
                self.ranges
                    .extend_from_slice(&places.ranges[before.ranges..]);
            }
        }
        Ok(())
    }

    #[inline]
    fn rows<Row: Encode>(
        &mut self,
        put: impl FnOnce(&mut Self) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        part_of_rows!(Row, self, self.deeper::<Row>(put))
    }

    fn deeper<T: Encode>(
        &mut self,
        put: impl FnOnce(&mut Self) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let outer = self.writer.depth;
        self.writer.depth = deeper(outer, const { levels::<T>() })?;
        let result = put(self);

        self.writer.depth = outer;
        result
    }
}
impl Limited for SecretTracker<'_> {
    fn limits(&mut self) -> &mut Option<&'static Limits> {
        &mut self.writer.limits
    }
}
impl Sink for SecretTracker<'_> {
    type Outer = ();

    fn sized(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        self.record(|writer| writer.sized(put))
    }

    fn is_secret(&self) -> bool {
        self.writer.secret
    }

    fn charge(&mut self, bytes: usize) {
        self.writer.charge(bytes);
    }

    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        self.writer.foreign(run)
    }

    fn number<N: Number>(&mut self, value: N) {
        self.writer.number(value);
    }

    fn wide(&mut self, value: u128) {
        self.writer.wide(value);
    }

    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self, tag: usize) {
        self.writer.tag::<VARIANTS, GROUPS>(tag);
    }

    fn enter(&mut self, _: usize, _: Slots) -> Result<(), PakError> {
        Ok(())
    }

    fn leave(&mut self, (): ()) {}

    fn text(&mut self, text: &str, room: usize) -> Result<(), PakError> {
        self.writer.text(text, room)
    }

    fn list<T: Encode>(&mut self, values: &[T], item: usize) -> Result<(), PakError> {
        let bulk = T::BULK || T::FLAT || T::SLOTS.only_numbers();
        let packing = self.writer.packing(values);
        if bulk || values.is_empty() || packing == Packing::Table {
            return self.record(|writer| writer.list(values, item));
        }

        self.check_max(values.len(), "values")?;
        self.writer.items += values.len() as u64;
        self.charge(item.saturating_mul(values.len()));
        self.rows::<T>(|tracker| {
            tracker.writer.count(values.len(), false)?;
            tracker.writer.has_few_items |= packing == Packing::FewItems;
            let put = values.iter().try_for_each(|value| value.put_in(tracker));
            tracker.writer.has_few_items &= packing != Packing::FewItems;
            put
        })
    }

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        mut entries: impl Iterator<Item = E> + Clone,
        item: usize,
    ) -> Result<(), PakError> {
        if count == 0 || self.writer.packs::<E::Row>(count) {
            return self.record(|writer| writer.entries(count, entries, item));
        }

        self.check_max(count, "values")?;
        self.writer.items += count as u64;
        self.charge(item.saturating_mul(count));
        self.rows::<E::Row>(|tracker| {
            tracker.writer.count(count, false)?;
            entries.try_for_each(|entry| entry.put_entry(tracker))
        })
    }

    fn boxed<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(const { slot::<T>() });
        self.deeper::<T>(|tracker| value.put_in(tracker))
    }

    fn array<T: Encode, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        values.iter().try_for_each(|value| value.put_in(self))
    }

    fn numbers<T: Number, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        self.writer.numbers(values)
    }

    fn bytes<const N: usize>(&mut self, bytes: &[u8; N]) -> Result<(), PakError> {
        self.writer.bytes(bytes)
    }
}
