use crate::{
    Encode, Entry, Number, PakError, Sink, Slots, Writer, deeper, encode::encode_through, levels,
};
use std::{cell::RefCell, collections::VecDeque, iter, ops::Range};

/// Something that borrows can't be read back, so nobody could say where a handwritten value in it ends or if
/// it had a secret. The one who writes it knows both.
#[derive(Default)]
pub struct Notes {
    /// Where every handwritten value is that's not in a table, and the secrets in it. A `#[pak(secret)]` is in here
    /// too, but that one has a length anyway.
    pub values: VecDeque<(Range<usize>, Vec<Range<usize>>)>,
    /// The secrets in the tables.
    pub tables: Vec<Range<usize>>,
}
impl Notes {
    /// The handwritten value that starts here.
    pub fn take(&mut self, start: usize) -> Option<(Range<usize>, Vec<Range<usize>>)> {
        while let Some(note) = self.values.pop_front() {
            if note.0.start == start {
                return Some(note);
            }
        }
        None
    }
}

/// The same bytes as [`encode`](crate::encode()).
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
            open: None,
        };
        value.put_in(&mut noting)?;
        noting.close();

        notes.replace(noting.notes);
        Ok(())
    })?;
    Ok((bytes, notes.into_inner()))
}

/// How far it was at some point.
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
    /// Somebody's code has the writer since here. It's done when we get called again.
    open: Option<Start>,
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

    /// The secrets that went in since then. One that nobody knows the place of can be anywhere in there.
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

    fn close(&mut self) {
        if let Some(start) = self.open.take() {
            let range = start.at..self.writer.position();
            self.notes.values.push_back((range, self.since(start)));
        }
    }

    /// A list that goes out in one piece. A handwritten type in a table has its length there.
    fn whole(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let start = self.start();
        put(self.writer)?;

        let secrets = self.since(start);
        self.notes.tables.extend(secrets);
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

    fn stream(&mut self) -> Result<&mut Writer, PakError> {
        self.close();
        self.open = Some(self.start());
        Ok(self.writer)
    }

    fn is_secret(&self) -> bool {
        self.writer.secret
    }

    fn charge(&mut self, bytes: usize) {
        self.writer.charge(bytes);
    }

    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        self.close();
        self.writer.foreign(run)
    }

    fn number<N: Number>(&mut self, value: N) {
        self.close();
        self.writer.number(value);
    }

    fn wide(&mut self, value: u128) {
        self.close();
        self.writer.wide(value);
    }

    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self, tag: usize) {
        self.close();
        self.writer.tag::<VARIANTS, GROUPS>(tag);
    }

    fn enter(&mut self, _: usize, _: Slots) -> Result<(), PakError> {
        Ok(())
    }

    fn leave(&mut self, (): ()) {}

    fn text(&mut self, text: &str) -> Result<(), PakError> {
        self.close();
        self.writer.text(text)
    }

    fn list<T: Encode>(&mut self, values: &[T], item: usize) -> Result<(), PakError> {
        self.close();
        let is_whole = T::BULK || T::FLAT || T::SLOTS.only_numbers();
        if is_whole || values.is_empty() || self.writer.packs::<T>(values.len()) {
            return self.whole(|writer| writer.list(values, item));
        }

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
        self.close();
        if count == 0 || self.writer.packs::<E::Row>(count) {
            return self.whole(|writer| writer.entries(count, entries, item));
        }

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
        self.close();
        self.writer.numbers(values)
    }

    fn bytes<const N: usize>(&mut self, bytes: &[u8; N]) -> Result<(), PakError> {
        self.close();
        self.writer.bytes(bytes)
    }
}
