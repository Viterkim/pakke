use crate::{
    Encode, Entry, Number, PakError, Sink, Slots, Writer, deeper, encode::encode_through, levels,
};
use std::{cell::RefCell, iter, ops::Range};

pub type Notes = Vec<Range<usize>>;

#[track_caller]
pub fn encode<T: Encode>(value: &T) -> Result<(Vec<u8>, Notes), (PakError, String)> {
    let notes = RefCell::default();
    let bytes = encode_through::<T>(|writer| {
        #[cfg(feature = "zeroize")]
        {
            writer.bytes.places = Some(Default::default());
        }
        let mut noting = Noting {
            writer,
            notes: Notes::default(),
        };
        value.put_in(&mut noting)?;

        notes.replace(noting.notes);
        Ok(())
    })?;
    Ok((bytes, notes.into_inner()))
}

#[derive(Clone, Copy)]
struct Start {
    at: usize,
    secrets: usize,
    known: usize,
    #[cfg_attr(not(feature = "zeroize"), expect(dead_code))]
    ranges: usize,
}

struct Noting<'a> {
    writer: &'a mut Writer,
    notes: Notes,
}
impl Noting<'_> {
    fn start(&self) -> Start {
        #[cfg(feature = "zeroize")]
        let (secrets, places) = (self.writer.bytes.secrets, &self.writer.bytes.places);
        #[cfg(feature = "zeroize")]
        let (known, ranges) = match places {
            Some(places) => (places.known, places.ranges.len()),
            None => (0, 0),
        };
        #[cfg(not(feature = "zeroize"))]
        let (secrets, known, ranges) = (0, 0, 0);

        Start {
            at: self.writer.position(),
            secrets,
            known,
            ranges,
        }
    }

    fn since(&self, start: Start) -> Vec<Range<usize>> {
        let now = self.start();
        if now.secrets - start.secrets != now.known - start.known {
            return iter::once(start.at..now.at).collect();
        }

        #[cfg(feature = "zeroize")]
        if let Some(places) = &self.writer.bytes.places {
            return places.ranges[start.ranges..].to_vec();
        }
        Vec::new()
    }

    fn whole(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let start = self.start();
        put(self.writer)?;

        let secrets = self.since(start);
        self.notes.extend(secrets);
        Ok(())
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
impl Sink for Noting<'_> {
    type Outer = ();

    fn sized(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        self.whole(|writer| writer.sized(put))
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

    fn text(&mut self, text: &str) -> Result<(), PakError> {
        self.writer.text(text)
    }

    fn list<T: Encode>(&mut self, values: &[T], item: usize) -> Result<(), PakError> {
        let is_whole = T::BULK || T::FLAT || T::SLOTS.only_numbers();
        if is_whole || values.is_empty() || self.writer.packs::<T>(values.len()) {
            return self.whole(|writer| writer.list(values, item));
        }

        self.writer.items += values.len() as u64;
        self.charge(item.saturating_mul(values.len()));
        self.deeper::<T>(|noting| {
            noting.writer.count(values.len(), false)?;
            values.iter().try_for_each(|value| value.put_in(noting))
        })
    }

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        entries: impl Iterator<Item = E>,
        item: usize,
    ) -> Result<(), PakError> {
        if count == 0 || self.writer.packs::<E::Row>(count) {
            return self.whole(|writer| writer.entries(count, entries, item));
        }

        self.writer.items += count as u64;
        self.charge(item.saturating_mul(count));
        let mut entries = entries;
        self.deeper::<E::Row>(|noting| {
            noting.writer.count(count, false)?;
            entries.try_for_each(|entry| entry.put_entry(noting))
        })
    }

    fn boxed<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(const { crate::slot::<T>() });
        self.deeper::<T>(|noting| value.put_in(noting))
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
