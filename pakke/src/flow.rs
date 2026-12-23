use super::{
    Encode, Guard, Kind, Lane, Pak, PakError, Reader, Slots, Writer, table::write, types::Budget,
};
use alloc::vec::Vec;

/// Where a type puts what's in it, a [`Writer`] or a row in a table.
pub trait Sink: Sized {
    /// Where we were before going into a variant.
    type Outer;

    /// Where a handwritten type or a secret writes.
    fn stream(&mut self) -> Result<&mut Writer, PakError>;

    fn is_secret(&self) -> bool;

    /// Counts memory the reader is going to need.
    fn charge(&mut self, bytes: usize);

    /// Runs somebody else's code, which can call [`encode`](super::encode()) on its own.
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R;

    fn number<N: Number>(&mut self, value: N);

    fn wide(&mut self, value: u128);

    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self, tag: usize);

    fn enter(&mut self, group: usize, slots: Slots) -> Result<Self::Outer, PakError>;

    fn leave(&mut self, outer: Self::Outer);

    /// A variant with one thing in it.
    #[cfg_attr(fast, inline(always))]
    fn variant<const VARIANTS: usize, const GROUPS: usize>(
        &mut self,
        tag: usize,
        group: usize,
        value: &impl Encode,
    ) -> Result<(), PakError> {
        #[cfg_attr(fast, inline(always))]
        fn slots<T: Encode>(_: &T) -> Slots {
            T::SLOTS
        }

        self.tag::<VARIANTS, GROUPS>(tag);
        let outer = self.enter(group, slots(value))?;
        value.put_in(self)?;

        self.leave(outer);
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), PakError>;

    /// `item` is the memory each one needs on the other end.
    fn list<T: Encode>(&mut self, values: &[T], item: usize) -> Result<(), PakError>;

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        entries: impl Iterator<Item = E>,
        item: usize,
    ) -> Result<(), PakError>;

    fn boxed<T: Encode>(&mut self, value: &T) -> Result<(), PakError>;

    fn array<T: Encode, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError>;

    fn numbers<T: Number, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError>;

    fn bytes<const N: usize>(&mut self, bytes: &[u8; N]) -> Result<(), PakError>;
}

/// Why it failed is in the budget. A `Result` puts its error on top of the value, so with a
/// pointer in there all the small fields of a row go through memory to get out of its way.
pub struct Failed;

/// The same way back, a [`Reader`] or a row in a table.
pub trait Source<'a>: Sized {
    type Outer;

    fn budget(&self) -> &'a Budget;

    #[cfg_attr(fast, inline(always))]
    fn check<T>(&self, result: Result<T, PakError>) -> Result<T, Failed> {
        self.budget().check(result)
    }

    fn fail(&self, error: PakError) -> Failed {
        self.budget().fail(error)
    }

    /// Says which field it was.
    fn blame(&self, ty: &'static str, field: &'static str) -> Failed {
        self.budget().blame(ty, field)
    }

    fn stream(&mut self) -> Result<&mut Reader<'a>, Failed>;

    /// `None` in a table.
    fn plain(&mut self) -> Option<&mut Reader<'a>> {
        None
    }

    fn is_secret(&self) -> bool;

    fn charge(&mut self, bytes: usize) -> Result<(), Failed>;

    /// Runs somebody else's code, which can call [`decode`](super::decode()) on its own.
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R;

    fn number<N: Number>(&mut self) -> Result<N, Failed>;

    fn wide(&mut self) -> Result<u128, Failed>;

    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self) -> Result<usize, Failed>;

    fn enter(&mut self, group: usize, slots: Slots) -> Result<Self::Outer, Failed>;

    fn leave(&mut self, outer: Self::Outer);

    #[cfg_attr(fast, inline(always))]
    fn variant<T: Pak>(&mut self, group: usize) -> Result<T, Failed> {
        let outer = self.enter(group, T::SLOTS)?;
        let value = T::get_from(self)?;

        self.leave(outer);
        Ok(value)
    }

    fn text(&mut self, max: usize) -> Result<&'a str, Failed>;

    #[cfg_attr(fast, inline(always))]
    fn list<T: Pak>(
        &mut self,
        max: usize,
        item: usize,
        wipe: fn(&mut Vec<T>, bool),
    ) -> Result<Vec<T>, Failed> {
        let mut values = Vec::new();
        let mut guard = Guard::new(&mut values, wipe, self.is_secret());
        self.fill(&mut *guard, max, item)?;

        guard.disarm();
        Ok(values)
    }

    /// Says how many there were, two of them can end up as one in a map.
    fn fill<T: Pak>(
        &mut self,
        into: &mut impl Fill<T>,
        max: usize,
        item: usize,
    ) -> Result<usize, Failed>;

    fn boxed<T: Pak>(&mut self) -> Result<T, Failed>;

    fn array<T: Pak, const N: usize>(&mut self) -> Result<[T; N], Failed>;

    fn numbers<T: Number, const N: usize>(&mut self, values: &mut [T; N]) -> Result<(), Failed>;

    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], Failed>;
}

/// What a list or a map puts its items in while they're read.
pub trait Fill<T> {
    /// Eight bools share a byte in a short list. In a set each of them has its own.
    const LIST: bool = false;

    fn reserve(&mut self, count: usize) -> Result<(), PakError>;

    fn add(&mut self, value: T) -> Result<(), PakError>;

    fn add_all(&mut self, values: impl ExactSizeIterator<Item = T>) -> Result<(), PakError> {
        let mut values = values;
        values.try_for_each(|value| self.add(value))
    }
}

/// One item of a list, or the key and value of a map.
pub trait Entry {
    type Row: Encode;

    fn put_entry(self, sink: &mut impl Sink) -> Result<(), PakError>;

    fn put_row(self, table: &mut write::Table, depth: usize) -> Result<(), PakError>;
}
impl<T: Encode> Entry for &T {
    type Row = T;

    #[cfg_attr(fast, inline(always))]
    fn put_entry(self, sink: &mut impl Sink) -> Result<(), PakError> {
        self.put_in(sink)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_row(self, table: &mut write::Table, depth: usize) -> Result<(), PakError> {
        T::put_rows(core::slice::from_ref(self), table, depth)
    }
}

/// Something that takes one column.
pub trait Number: Pak + Copy {
    type Lane: Lane;

    const KIND: Kind;
    /// In a list with nothing else in it.
    const LIST: Kind = Self::KIND;
    const ZERO: Self;

    fn lane(self) -> Self::Lane;

    fn of_lane(lane: Self::Lane) -> Option<Self>;

    /// What's wrong with a lane that isn't one of these.
    #[cold]
    fn refuse(lane: Self::Lane) -> PakError {
        Self::KIND.refuse(lane.wide())
    }

    /// The same memory, when it already looks like the column.
    fn lanes(_: &[Self]) -> Option<&[Self::Lane]> {
        None
    }

    /// The same the other way, when every lane is one of these.
    fn lanes_mut(_: &mut [Self]) -> Option<&mut [Self::Lane]> {
        None
    }

    /// From a column with nothing packed.
    fn of_bytes(_: &[u8]) -> Option<Vec<Self>> {
        None
    }

    /// The same for rows of them, that's one long list with another type.
    fn of_rows<const N: usize, const M: usize>(_: &[u8]) -> Option<Vec<[[Self; N]; M]>> {
        None
    }

    /// From a column with one bit each.
    fn of_bits(_: &[u8]) -> Option<Vec<Self>> {
        None
    }

    fn write(self, writer: &mut Writer);

    fn read(reader: &mut Reader<'_>) -> Result<Self, Failed>;

    #[inline]
    fn write_all(values: &[Self], writer: &mut Writer) {
        values.iter().for_each(|value| value.write(writer));
    }

    #[inline]
    fn read_all(reader: &mut Reader<'_>, values: &mut [Self]) -> Result<(), Failed> {
        for value in values {
            *value = Self::read(reader)?;
        }
        Ok(())
    }
}
