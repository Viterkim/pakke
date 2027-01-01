use super::{
    Encode, Entry, Limited, Limits, Message, Number, PakError, Sink, Slots, Writer, deeper,
    encode::{Effort, measured},
    length_of, levels,
    limits::part_of_rows,
    slot,
};
use alloc::string::String;

/// Estimates how many bytes [`encode`](crate::encode()) needs with every number at its longest.
/// Add the next row before checking whether the list fits. Pakke uses the current variants and list lengths.
/// Pakke counts `IpAddr` and `SocketAddr` as IPv6 even for IPv4 addresses.
///
/// Strings count as their `max_len` in bytes. Without a limit we use the current length, so
/// `85` sent `as = String` only counts as two digits. For `as = Vec<..>` we count the items after
/// conversion. Bytes written by hand without [`Writer::write`] count as they are.
///
/// The estimate can exceed the message's `max_len`. [`encode`](crate::encode()) checks the actual size.
///
/// Above 8 MiB of memory use, padding can add a few bytes beyond the estimate. Without `std`,
/// lists of handwritten types can exceed the estimate by more (19% for an enum containing lists of itself).
#[track_caller]
pub fn longest_len<T: Message + ?Sized>(value: &T) -> Result<usize, (PakError, String)> {
    measured::<T>("longest_len", |writer| {
        writer.effort = Effort::Rows;
        writer.longest = true;
        value.longest_root(writer)
    })
}

pub struct Longest<'w> {
    pub writer: &'w mut Writer,
}
impl Longest<'_> {
    fn add(&mut self, bytes: usize) {
        self.writer.skipped = self.writer.skipped.saturating_add(bytes);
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
impl Limited for Longest<'_> {
    fn limits(&mut self) -> &mut Option<&'static Limits> {
        &mut self.writer.limits
    }
}
impl Sink for Longest<'_> {
    type Outer = ();

    fn sized(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        self.writer.sized(put)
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

    fn aside<R>(&mut self, run: impl FnOnce() -> R) -> R {
        self.writer.aside(run)
    }

    fn is_counted(&mut self, most: usize) -> bool {
        self.add(most);
        true
    }

    fn number<N: Number>(&mut self, _: N) {
        self.add(const { N::KIND.longest() });
    }

    fn wide(&mut self, _: u128) {
        self.add(const { u128::BITS.div_ceil(7) as usize });
    }

    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self, tag: usize) {
        self.writer.tag::<VARIANTS, GROUPS>(tag);
    }

    fn enter(&mut self, _: usize, _: Slots) -> Result<(), PakError> {
        Ok(())
    }

    fn leave(&mut self, (): ()) {}

    fn text(&mut self, text: &str, room: usize) -> Result<(), PakError> {
        self.check_max(text.len(), "bytes")?;
        let limits = *self.limits();
        let length = match limits.map_or(room, |limits| limits.max_len.min(room)) {
            usize::MAX => text.len(),
            max => max,
        };
        self.add(length.saturating_add(length_of(length as u64)));
        Ok(())
    }

    fn list<T: Encode>(&mut self, values: &[T], item: usize) -> Result<(), PakError> {
        self.check_max(values.len(), "values")?;
        if values.is_empty() {
            return self.writer.count(0, false);
        }
        self.writer.items += if T::BYTE { 0 } else { values.len() as u64 };
        self.charge(item.saturating_mul(values.len()));
        self.rows::<T>(|longest| {
            longest.writer.count(values.len(), false)?;
            if T::BYTE || T::BITS {
                longest.add(match T::BYTE {
                    true => values.len(),
                    false => values.len().div_ceil(8),
                });
                return Ok(());
            }
            values.iter().try_for_each(|value| value.put_in(longest))
        })
    }

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        mut entries: impl Iterator<Item = E> + Clone,
        item: usize,
    ) -> Result<(), PakError> {
        self.check_max(count, "values")?;
        if count == 0 {
            return self.writer.count(0, false);
        }
        self.writer.items += count as u64;
        self.charge(item.saturating_mul(count));
        self.rows::<E::Row>(|longest| {
            longest.writer.count(count, false)?;
            entries.try_for_each(|entry| entry.put_entry(longest))
        })
    }

    fn boxed<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(const { slot::<T>() });
        self.deeper::<T>(|longest| value.put_in(longest))
    }

    fn array<T: Encode, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        values.iter().try_for_each(|value| value.put_in(self))
    }

    fn numbers<T: Number, const N: usize>(&mut self, _: &[T; N]) -> Result<(), PakError> {
        self.add(match T::BITS {
            true => N.div_ceil(8),
            false => N * T::KIND.longest(),
        });
        Ok(())
    }

    fn bytes<const N: usize>(&mut self, _: &[u8; N]) -> Result<(), PakError> {
        self.add(N);
        Ok(())
    }
}
