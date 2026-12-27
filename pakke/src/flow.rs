use super::{
    Encode, Guard, Kind, Lane, MaxLen, Pak, PakError, Reader, Slots, Writer, allowed, table::write,
    types::Budget,
};
use alloc::vec::Vec;
use core::{marker::PhantomData, mem};

// In `Option<Vec<String>>`, `max_len` counts strings and expires even on `None`.
#[cfg_attr(fast, inline(always))]
pub fn put_max<T: MaxLen, S: Sink>(
    sink: &mut S,
    max: usize,
    put: impl FnOnce(&mut S) -> Result<(), PakError>,
) -> Result<(), PakError> {
    struct Restore<'s, S: Sink>(&'s mut S, usize);
    impl<S: Sink> Drop for Restore<'_, S> {
        fn drop(&mut self) {
            *self.0.max() = self.1;
        }
    }

    let outer = *sink.max();
    *sink.max() = outer.min(max);
    put(Restore(sink, outer).0)
}

#[cfg_attr(fast, inline(always))]
pub fn get_max<'a, T: MaxLen, S: Source<'a>, R>(
    source: &mut S,
    max: usize,
    get: impl FnOnce(&mut S) -> Result<R, Failed>,
) -> Result<R, Failed> {
    struct Restore<'s, 'a, S: Source<'a>>(&'s mut S, usize, PhantomData<&'a ()>);
    impl<'a, S: Source<'a>> Drop for Restore<'_, 'a, S> {
        fn drop(&mut self) {
            *self.0.max() = self.1;
        }
    }

    let outer = *source.max();
    *source.max() = outer.min(max);
    get(Restore(source, outer, PhantomData).0)
}

pub trait Sink: Sized {
    type Outer;

    fn max(&mut self) -> &mut usize;

    #[cfg_attr(fast, inline(always))]
    fn check_max(&mut self, count: usize, unit: &'static str) -> Result<(), PakError> {
        let max = mem::replace(self.max(), usize::MAX);
        allowed(count, max, unit)
    }

    fn sized(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError>;

    fn is_secret(&self) -> bool;

    fn charge(&mut self, bytes: usize);

    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R;

    fn number<N: Number>(&mut self, value: N);

    fn wide(&mut self, value: u128);

    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self, tag: usize);

    fn enter(&mut self, group: usize, slots: Slots) -> Result<Self::Outer, PakError>;

    fn leave(&mut self, outer: Self::Outer);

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

// Keep the error in `Budget` so small fields still fit in registers on success.
pub struct Failed;

pub trait Source<'a>: Sized {
    type Outer;

    fn budget(&self) -> &'a Budget;

    fn max(&mut self) -> &mut usize;

    #[cfg_attr(fast, inline(always))]
    fn check_max(&mut self, count: usize, unit: &'static str) -> Result<(), Failed> {
        let max = mem::replace(self.max(), usize::MAX);
        self.check(self.budget().within(count, max, unit))
    }

    #[cfg_attr(fast, inline(always))]
    fn check<T>(&self, result: Result<T, PakError>) -> Result<T, Failed> {
        self.budget().check(result)
    }

    fn fail(&self, error: PakError) -> Failed {
        self.budget().fail(error)
    }

    fn blame(&self, ty: &'static str, field: &'static str) -> Failed {
        self.budget().blame(ty, field)
    }

    fn sized(&mut self) -> Result<Reader<'a>, Failed>;

    fn plain(&mut self) -> Option<&mut Reader<'a>> {
        None
    }

    fn is_secret(&self) -> bool;

    fn charge(&mut self, bytes: usize) -> Result<(), Failed>;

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

    fn text(&mut self) -> Result<&'a str, Failed>;

    #[cfg_attr(fast, inline(always))]
    fn list<T: Pak>(&mut self, item: usize, wipe: fn(&mut Vec<T>, bool)) -> Result<Vec<T>, Failed> {
        let mut values = Vec::new();
        let mut guard = Guard::new(&mut values, wipe, self.is_secret());
        self.fill(&mut *guard, item)?;

        guard.disarm();
        Ok(values)
    }

    fn fill<T: Pak>(&mut self, into: &mut impl Fill<T>, item: usize) -> Result<usize, Failed>;

    fn boxed<T: Pak>(&mut self) -> Result<T, Failed>;

    fn array<T: Pak, const N: usize>(&mut self) -> Result<[T; N], Failed>;

    fn numbers<T: Number, const N: usize>(&mut self, values: &mut [T; N]) -> Result<(), Failed>;

    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], Failed>;
}

pub trait Fill<T> {
    const LIST: bool = false;

    fn reserve(&mut self, count: usize) -> Result<(), PakError>;

    fn add(&mut self, value: T) -> Result<(), PakError>;

    fn add_all(&mut self, mut values: impl ExactSizeIterator<Item = T>) -> Result<(), PakError> {
        values.try_for_each(|value| self.add(value))
    }
}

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

pub trait Number: Pak + Copy {
    type Lane: Lane;

    const KIND: Kind;
    const LIST: Kind = Self::KIND;
    const ZERO: Self;

    fn lane(self) -> Self::Lane;

    fn of_lane(lane: Self::Lane) -> Option<Self>;

    #[cold]
    fn refuse(lane: Self::Lane) -> PakError {
        Self::KIND.refuse(lane.wide())
    }

    fn lanes(_: &[Self]) -> Option<&[Self::Lane]> {
        None
    }

    fn lanes_mut(_: &mut [Self]) -> Option<&mut [Self::Lane]> {
        None
    }

    fn of_bytes(_: &[u8]) -> Option<Vec<Self>> {
        None
    }

    fn of_rows<const N: usize, const M: usize>(_: &[u8]) -> Option<Vec<[[Self; N]; M]>> {
        None
    }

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
