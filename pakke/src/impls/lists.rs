use super::boxes::shared_size;
use crate::{
    Encode, Failed, Fill, GetMax, Guard, Held, MaxLen, Most, Pak, PakError, PakReason, Parts,
    Reader, Shape, Sink, Slots, Source, TABLE_STACK, Walk, Writer,
    sealed::Sealed,
    slot, stack_size,
    table::{CHUNK, Group, array_columns, length, read, write},
    types::Budget,
    within,
};
#[cfg(feature = "zeroize")]
use crate::{Field, FieldList};
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc;
use alloc::{borrow::Cow, boxed::Box, collections::VecDeque, rc::Rc, vec::Vec};
use arrayvec::ArrayVec;
use core::mem;
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

impl<T> Fill<T> for Vec<T> {
    const LIST: bool = true;

    #[inline]
    fn reserve(&mut self, count: usize) -> Result<(), PakError> {
        if self.capacity() == 0 && count.saturating_mul(size_of::<T>()) <= 1024 {
            *self = Self::with_capacity(count);
            return Ok(());
        }

        match self.try_reserve_exact(count) {
            Ok(()) => Ok(()),
            Err(error) => Err(PakReason::Allocation { count, error }.into()),
        }
    }

    #[cfg_attr(fast, inline(always))]
    fn add(&mut self, value: T) -> Result<(), PakError> {
        // Never happens after `reserve`, but without the check and the forget LLVM builds every row on the
        // stack first.
        if self.len() == self.capacity() {
            mem::forget(value);
            return Err(wrong_length());
        }

        self.push(value);
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn add_all(&mut self, values: impl ExactSizeIterator<Item = T>) -> Result<(), PakError> {
        if self.capacity() - self.len() < values.len() {
            return Err(wrong_length());
        }

        self.extend(values);
        Ok(())
    }
}
impl<T, const N: usize> Fill<T> for ArrayVec<T, N> {
    const LIST: bool = true;

    #[cfg_attr(fast, inline(always))]
    fn reserve(&mut self, count: usize) -> Result<(), PakError> {
        within(count, N, "values")
    }

    #[cfg_attr(fast, inline(always))]
    fn add(&mut self, value: T) -> Result<(), PakError> {
        if self.is_full() {
            return Err(wrong_length());
        }

        self.push(value);
        Ok(())
    }
}

#[cold]
pub fn wrong_length() -> PakError {
    PakError::invalid("wrong array length", None)
}

#[cfg_attr(fast, inline(always))]
pub fn array<T: Pak, const N: usize>(
    budget: &Budget,
    secret: bool,
    mut next: impl FnMut() -> Result<T, Failed>,
) -> Result<[T; N], Failed> {
    if const { N <= 256 && size_of::<[T; N]>() <= 1024 } {
        let mut values = ArrayVec::<T, N>::new();
        let mut guard = Guard::new(
            &mut values,
            |values, secret| values.iter_mut().for_each(|value| value.wipe(secret)),
            secret,
        );
        for _ in 0..N {
            guard.push(next()?);
        }
        guard.disarm();

        return values.into_inner().map_err(|_| budget.fail(wrong_length()));
    }

    let mut values = Vec::new();
    budget.check(Fill::reserve(&mut values, N))?;
    let mut guard = Guard::new(&mut values, Encode::wipe, secret);
    for _ in 0..N {
        guard.push(next()?);
    }
    guard.disarm();

    // A field in here can be secret when the array isn't, and moving it out leaves a copy.
    #[cfg(feature = "zeroize")]
    {
        let array = values.drain(..).collect::<ArrayVec<T, N>>().into_inner();
        values.spare_capacity_mut().zeroize();
        array.map_err(|_| budget.fail(wrong_length()))
    }

    #[cfg(not(feature = "zeroize"))]
    values.try_into().map_err(|_| budget.fail(wrong_length()))
}

macro_rules! list {
    (
        $ty:ty, $label:literal, $inline:expr, $(const $n:ident,)? $(where $bound:ident,)?
        put |$value:ident, $sink:ident| $put:expr,
        get |$source:ident, $max:ident| $get:expr,
        wipe |$wiped:ident, $secret:ident| $wipe:expr,
        $(encode { $($encode:item)* } decode { $($decode:item)* })?
    ) => {
        impl<T: Encode $(+ $bound)? $(, const $n: usize)?> Encode for $ty {
            type Bytes = T::Bytes;

            const SHOWS: bool = T::SHOWS;
            const INLINE: usize = $inline;
            const SLOTS: Slots = Slots::LIST;
            const MOST: Most = most::<T>(Self::HELD);

            #[cfg(feature = "zeroize")]
            fn wipe(&mut self, $secret: bool) {
                let $wiped = self;
                $wipe
            }

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!($label $(, $n)?));
                shape.item::<T>("item");
            }

            fn columns(walk: &mut dyn Walk) {
                walk.list(Group::list::<T>(slot::<T>()));
            }

            #[inline]
            fn initial_capacity(&self) -> usize {
                let item = T::INLINE.min(8) + usize::from(T::HANDWRITTEN);
                let bytes = self.len().saturating_mul(item);
                bytes.min(4096) + 4
            }

            #[inline]
            fn put_in<S: Sink>(&self, $sink: &mut S) -> Result<(), PakError> {
                let $value = self;
                $put
            }

            $($($encode)*)?

            through!(encode);
        }
        impl<T: Pak $(+ $bound)? $(, const $n: usize)?> Pak for $ty {
            fn parts(parts: &mut impl Parts) {
                parts.part::<T>();
            }

            #[inline]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                Self::get_max(source, usize::MAX)
            }

            $($($decode)*)?

            through!(decode);
        }
        impl<T $(: $bound)? $(, const $n: usize)?> Sealed for $ty {}
        impl<T: Encode $(+ $bound)? $(, const $n: usize)?> MaxLen for $ty {
            const HELD: Held = Held {
                $(room: $n,)?
                ..Held::list(T::MOST, slot::<T>())
            };

            #[inline]
            fn max_len_count(&self) -> usize {
                self.len()
            }

            fn count_in(reader: &mut Reader<'_>) -> Result<usize, PakError> {
                length(reader.unsigned()? / 2)
            }
        }
        impl<T: Pak $(+ $bound)? $(, const $n: usize)?> GetMax for $ty {
            #[inline]
            fn get_max<'a, S: Source<'a>>(
                $source: &mut S,
                $max: usize,
            ) -> Result<Self, Failed> {
                $get
            }
        }
    };
}
macro_rules! shared_list {
    ($ptr:ident, $label:literal) => {
        list!(
            $ptr<[T]>,
            $label,
            shared_size::<T>(16),
            put | values,
            sink | sink.list::<T>(values, const { slot::<T>() }),
            get | source,
            max | {
                let mut values = read_list(source, max)?;
                let guard = Guard::new(&mut values, Encode::wipe, source.is_secret());
                source.charge(guard.len().saturating_mul(const { slot::<T>() }))?;
                guard.disarm();

                let shared = values.drain(..).collect();
                #[cfg(feature = "zeroize")]
                values.spare_capacity_mut().zeroize();
                Ok(shared)
            },
            wipe | values,
            secret | {
                if let Some(values) = Self::get_mut(values) {
                    values.iter_mut().for_each(|value| value.wipe(secret));
                }
            },
        );
    };
}

const fn most<T: Encode>(held: Held) -> Most {
    match held.room {
        usize::MAX if T::BYTE => Most::text(usize::MAX),
        usize::MAX => T::MOST.endless(slot::<T>(), T::MIN_ROWS),
        room => Most::limited(held, room),
    }
}

#[cfg_attr(fast, inline(always))]
fn read_list<'a, T: Pak, S: Source<'a>>(source: &mut S, max: usize) -> Result<Vec<T>, Failed> {
    source.list(max, const { slot::<T>() }, Encode::wipe)
}

list!(
    Vec<T>,
    "Vec",
    shared_size::<T>(16),
    put | values,
    sink | sink.list::<T>(values, const { slot::<T>() }),
    get | source,
    max | read_list(source, max),
    wipe | values,
    secret | {
        values.iter_mut().for_each(|value| value.wipe(secret));

        // A small enum variant can carry a secret from before it in the bytes it doesn't use.
        values.clear();
        values.spare_capacity_mut().zeroize();
    },
    encode {
        #[cfg(feature = "zeroize")]
        fn empty() -> Option<Self> {
            Some(Self::new())
        }
    }
    decode {
        #[cfg(feature = "zeroize")]
        fn get_secret(reader: &mut Reader<'_>) -> Result<Self, Failed>
        where
            Self: crate::Wipe,
        {
            FieldList::pakke_read(&&Field::<Self>::NEW, reader)
        }
    }
);
list!(
    Box<[T]>,
    "Box<[_]>",
    shared_size::<T>(16),
    put | values,
    sink | sink.list::<T>(values, const { slot::<T>() }),
    get | source,
    max | read_list(source, max).map(Vec::into_boxed_slice),
    wipe | values,
    secret | mem::take(values).into_vec().wipe(secret),
);
list!(
    Cow<'_, [T]>, "Cow<[_]>", shared_size::<T>(16), where Clone,
    put |values, sink| sink.list::<T>(values, const { slot::<T>() }),
    get |source, max| read_list(source, max).map(Cow::Owned),
    wipe |values, secret| {
        if let Cow::Owned(values) = values {
            values.wipe(secret);
        }
    },
);
list!(
    VecDeque<T>,
    "VecDeque",
    shared_size::<T>(16),
    put | values,
    sink | match values.as_slices() {
        (values, []) => sink.list::<T>(values, const { slot::<T>() }),
        (first, second) => T::put_deque(first, second, sink),
    },
    get | source,
    max | read_list(source, max).map(Self::from),
    wipe | values,
    secret | Vec::from(mem::take(values)).wipe(secret),
);
shared_list!(Rc, "Rc<[_]>");
#[cfg(target_has_atomic = "ptr")]
shared_list!(Arc, "Arc<[_]>");
#[cfg(feature = "arrayvec")]
list!(
    ArrayVec<T, N>, "ArrayVec<_, {}>",
    crate::aggregate_size::<Self>(Self::BORROWS, Self::ALIGN, &[&[4, T::INLINE.saturating_mul(N)]]), const N,
    put |values, sink| sink.list::<T>(values, const { slot::<T>() }),
    get |source, max| {
        let mut values = Self::new();
        let mut guard = Guard::new(&mut values, Encode::wipe, source.is_secret());
        source.fill(&mut *guard, max.min(N), const { slot::<T>() })?;

        guard.disarm();
        Ok(values)
    },
    wipe |values, secret| values.iter_mut().for_each(|value| value.wipe(secret)),
    encode {
        const BORROWS: bool = T::BORROWS;
        const ALIGN: usize = crate::alignment::<Self>(T::BORROWS, &[T::ALIGN]);
    }
    decode {}
);

impl<T: Encode, const N: usize> Encode for [T; N] {
    type Bytes = T::Bytes;

    const SHOWS: bool = T::SHOWS;
    // Going through a lot of nothing still takes time, so an item is at least a byte.
    const INLINE: usize = match T::INLINE {
        0 => N,
        size => size.saturating_mul(N),
    };
    const STACK: usize = stack_size(Self::INLINE.saturating_add(TABLE_STACK), &[&[T::STACK]]);
    const SLOTS: Slots = Slots::array::<T>(N);
    const MOST: Most = T::MOST.array(N);
    const ITEMS: Slots = if Self::FLAT {
        Slots::GROUP
    } else {
        Self::SLOTS
    };
    const BORROWS: bool = T::BORROWS;
    const ALIGN: usize = T::ALIGN;
    const FLAT: bool = T::FLAT && N > 0;
    const CHUNK: usize = if Self::FLAT { usize::MAX } else { CHUNK };
    const MIN_ROWS: usize = if Self::FLAT {
        T::MIN_ROWS.div_ceil(N)
    } else {
        32
    };

    #[cfg(feature = "zeroize")]
    fn wipe(&mut self, secret: bool) {
        self.iter_mut().for_each(|value| value.wipe(secret));
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("[_; {}]", N));
        shape.item::<T>("item");
    }

    fn copy(&self) -> Option<Self> {
        let mut values = ArrayVec::<T, N>::new();
        for value in self {
            values.push(value.copy()?);
        }
        values.into_inner().ok()
    }

    fn empty() -> Option<Self> {
        let mut values = ArrayVec::<T, N>::new();
        while !values.is_full() {
            values.push(T::empty()?);
        }
        values.into_inner().ok()
    }

    fn columns(walk: &mut dyn Walk) {
        array_columns::<T>(N, walk);
    }

    fn items(walk: &mut dyn Walk) {
        if Self::FLAT {
            walk.repeat(N, Group::inside(T::ITEMS, T::items));
        } else {
            Self::columns(walk);
        }
    }

    fn initial_capacity(&self) -> usize {
        Self::INLINE.min(4096)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        T::put_array(self, sink)
    }

    #[inline]
    fn put_rows(values: &[Self], table: &mut write::Table, depth: usize) -> Result<(), PakError> {
        if const { Self::FLAT } {
            return T::put_rows(values.as_flattened(), table.flat(values.len()), depth);
        }
        table.extend(values, depth)
    }

    fn put_list(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        if const { Self::FLAT } {
            return T::put_flat(values.len(), values.as_flattened(), writer);
        }
        writer.rows(values)
    }

    fn put_flat(rows: usize, values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        T::put_flat(rows, values.as_flattened(), writer)
    }

    through!(encode);
}
impl<T: Pak, const N: usize> Pak for [T; N] {
    fn parts(parts: &mut impl Parts) {
        parts.part::<T>();
    }

    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        T::get_array(source)
    }

    #[inline]
    fn get_rows(
        table: &mut read::Table<'_>,
        count: usize,
        into: &mut impl Fill<Self>,
    ) -> Result<(), Failed> {
        if const { Self::FLAT } {
            return table.read_flat(count, into);
        }
        table.read(count, into)
    }

    fn get_flat<const M: usize>(
        reader: &mut Reader<'_>,
        count: usize,
        packed: bool,
    ) -> Result<Vec<[Self; M]>, Failed> {
        if let Some(values) = T::get_raw(reader, count, packed) {
            return Ok(values);
        }

        let mut values = Vec::new();
        reader.check(Fill::reserve(&mut values, count))?;
        values.extend((0..count).map_while(|_| Self::blank()));

        let mut guard = Guard::new(&mut values, Encode::wipe, reader.is_secret());
        T::fill_flat(guard.as_flattened_mut().as_flattened_mut(), packed, reader)?;

        guard.disarm();
        Ok(values)
    }

    #[cfg_attr(fast, inline(always))]
    fn blank<const M: usize>() -> Option<[Self; M]> {
        let mut values = ArrayVec::new();
        for _ in 0..M {
            values.try_push(T::blank()?).ok()?;
        }
        values.into_inner().ok()
    }

    fn fill_flat(values: &mut [Self], packed: bool, reader: &mut Reader<'_>) -> Result<(), Failed> {
        T::fill_flat(values.as_flattened_mut(), packed, reader)
    }

    fn get_list(
        reader: &mut Reader<'_>,
        count: usize,
        packed: bool,
        wipe: fn(&mut Vec<Self>, bool),
    ) -> Result<Vec<Self>, Failed> {
        if const { Self::FLAT } {
            return T::get_flat(reader, count, packed);
        }

        let mut values = Vec::new();
        let mut guard = Guard::new(&mut values, wipe, reader.is_secret());
        reader.rows(count, packed, &mut *guard)?;

        guard.disarm();
        Ok(values)
    }

    through!(decode);
}
