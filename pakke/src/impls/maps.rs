#[cfg(feature = "std")]
use crate::opaque_size;
use crate::{
    Encode, Entry, Failed, Fill, Guard, Most, Pak, PakError, Parts, Shape, Sink, Slots, Source,
    Walk, aggregate_size, alignment, slot, stack_size,
    table::{Group, write::Table},
};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    vec::Vec,
};
#[cfg(feature = "std")]
use core::hash::{BuildHasher, Hash};
use core::mem;
#[cfg(feature = "std")]
use std::collections::{HashMap, HashSet};

pub struct Pair<K, V>(K, V);
impl<K: Encode, V: Encode> Encode for Pair<K, V> {
    type Bytes = together!(K::Bytes, V::Bytes);

    const SHOWS: bool = K::SHOWS || V::SHOWS;
    const INLINE: usize =
        aggregate_size::<Self>(Self::BORROWS, Self::ALIGN, &[&[K::INLINE, V::INLINE]]);
    const STACK: usize = stack_size(Self::INLINE, &[&[K::STACK, V::STACK]]);
    const SLOTS: Slots = Slots::sum(&[K::SLOTS, V::SLOTS]);
    const MOST: Most = Most::fields(&[K::MOST, V::MOST]);
    const BORROWS: bool = K::BORROWS || V::BORROWS;
    const ALIGN: usize = alignment::<Self>(Self::BORROWS, &[K::ALIGN, V::ALIGN]);

    fn columns(walk: &mut dyn Walk) {
        walk.fields("map", &[("key", K::columns), ("value", V::columns)]);
    }

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        put_pair(&self.0, &self.1, sink)
    }

    through!(encode);
}
impl<K: Pak, V: Pak> Pak for Pair<K, V> {
    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        let mut key = match K::get_from(source) {
            Ok(key) => key,
            Err(_) => return Err(source.blame("map", "key")),
        };
        let guard = Guard::new(&mut key, Encode::wipe, source.is_secret());

        match V::get_from(source) {
            Ok(value) => {
                guard.disarm();
                Ok(Self(key, value))
            }
            Err(_) => Err(source.blame("map", "value")),
        }
    }

    through!(decode);
}

impl<K: Encode, V: Encode> Entry for (&K, &V) {
    type Row = Pair<K, V>;

    #[cfg_attr(fast, inline(always))]
    fn put_entry(self, sink: &mut impl Sink) -> Result<(), PakError> {
        put_pair(self.0, self.1, sink)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_row(self, table: &mut Table, depth: usize) -> Result<(), PakError> {
        let mut row = table.next(<Pair<K, V>>::SLOTS, depth);
        put_pair(self.0, self.1, &mut row)
    }
}

#[cfg_attr(fast, inline(always))]
fn put_pair<K: Encode, V: Encode, S: Sink>(
    key: &K,
    value: &V,
    sink: &mut S,
) -> Result<(), PakError> {
    if let Err(error) = key.put_in(sink) {
        return Err(error.in_field("map", "key"));
    }
    if let Err(error) = value.put_in(sink) {
        return Err(error.in_field("map", "value"));
    }
    Ok(())
}

// A BTree node has eleven slots and can be just under half full. A HashMap keeps an eighth of
// its slots free, rounds up to a power of two and has at least four.
const fn item<T: Encode>() -> usize {
    slot::<T>().saturating_mul(3).saturating_add(8)
}
const fn first<T: Encode>() -> usize {
    slot::<T>().saturating_mul(11).saturating_add(128)
}

#[cfg(feature = "std")]
const fn hashed<H>() -> usize {
    let size = opaque_size::<H>();
    if size > 32 {
        32usize.saturating_add(size)
    } else {
        64
    }
}

#[cold]
fn merged(names: &[&str]) -> PakError {
    let name = names.first().copied().unwrap_or_default();
    PakError::new(format!(
        "two of its {name}s are the same, and one of them would be lost"
    ))
}

macro_rules! map {
    (
        $ty:ident<$($param:ident),+ $(; $hasher:ident)?>, $inline:expr, $row:ty,
        $key:ident: $($bound:path),+; $(#[$std:meta])?
        fill |$new:ident| $filling:expr, $forget:expr, $done:expr;
        items { $($name:literal: $item:ident),+ }
        wipe |$value:ident, $secret:ident| $wipe:expr $(,)?
    ) => {
        $(#[$std])?
        impl<$($param: Encode,)+ $($hasher)?> Encode for $ty<$($param,)+ $($hasher)?>
        where
            $key: $($bound +)+,
            $($hasher: BuildHasher + Default,)?
        {
            type Bytes = together!($($param::Bytes),+);

            const SHOWS: bool = $($param::SHOWS)||+;
            const INLINE: usize = $inline;
            const SLOTS: Slots = Slots::LIST;
            const MOST: Most = <$row>::MOST
                .endless(item::<$row>(), <$row>::MIN_ROWS)
                .with_memory(first::<$row>())
                .inside();

            #[cfg(feature = "zeroize")]
            fn wipe(&mut self, $secret: bool) {
                let $value = self;
                $wipe
            }

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!("{}", stringify!($ty)));
                $(shape.item::<$item>($name);)+
            }

            #[cfg(feature = "zeroize")]
            fn empty() -> Option<Self> {
                Some(Self::default())
            }

            fn columns(walk: &mut dyn Walk) {
                walk.list(Group::entries::<$row>(item::<$row>()));
            }

            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                if !self.is_empty() {
                    sink.charge(const { first::<$row>() });
                }
                sink.entries(self.len(), self.iter(), const { item::<$row>() })
            }

            through!(encode);
        }
        $(#[$std])?
        impl<$($param: Pak,)+ $($hasher)?> Pak for $ty<$($param,)+ $($hasher)?>
        where
            $key: $($bound +)+,
            $($hasher: BuildHasher + Default,)?
        {
            fn parts(parts: &mut impl Parts) {
                $(parts.part::<$item>();)+
            }

            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                let $new = Self::default();
                let mut values = $filling;
                let mut guard = Guard::new(&mut values, $forget, source.is_secret());
                let count = source.fill::<$row>(&mut *guard, usize::MAX, const { item::<$row>() })?;
                if !guard.is_empty() {
                    source.charge(const { first::<$row>() })?;
                }

                guard.disarm();
                let mut values = $done(values);
                if values.len() != count {
                    values.wipe(source.is_secret());
                    return Err(source.budget().fail(merged(&[$($name),+])));
                }
                Ok(values)
            }

            through!(decode);
        }
    };
}

map!(
    BTreeMap<K, V>, 64, Pair<K, V>, K: Ord;
    fill |new| Sorted::Tree(new), Sorted::wipe, Sorted::tree;
    items { "key": K, "value": V }
    wipe |map, secret| {
        // Moving a value out leaves its bytes in the node, so those get wiped where they are.
        map.values_mut().for_each(|value| value.wipe(secret));
        for mut key in mem::take(map).into_keys() {
            key.wipe(secret);
        }
    },
);
map!(
    BTreeSet<T>, 64, T, T: Ord;
    fill |new| Sorted::Tree(new), Sorted::wipe, Sorted::tree;
    items { "item": T }
    wipe |set, secret| {
        for mut value in mem::take(set) {
            value.wipe(secret);
        }
    },
);
map!(
    HashMap<K, V; H>, hashed::<H>(), Pair<K, V>, K: Eq, Hash; #[cfg(feature = "std")]
    fill |new| new, Encode::wipe, core::convert::identity;
    items { "key": K, "value": V }
    wipe |map, secret| {
        map.values_mut().for_each(|value| value.wipe(secret));
        for (mut key, _) in map.drain() {
            key.wipe(secret);
        }
    },
);
map!(
    HashSet<T; H>, hashed::<H>(), T, T: Eq, Hash; #[cfg(feature = "std")]
    fill |new| new, Encode::wipe, core::convert::identity;
    items { "item": T }
    wipe |set, secret| {
        for mut value in set.drain() {
            value.wipe(secret);
        }
    },
);

// The last one of two with the same key wins, and the other one can have a secret in it.
macro_rules! fill_map {
    () => {
        fn add(&mut self, Pair(key, value): Pair<K, V>) -> Result<(), PakError> {
            #[cfg(feature = "zeroize")]
            if let Some(old) = self.get_mut(&key) {
                let (mut key, mut old) = (key, mem::replace(old, value));
                key.wipe(true);
                old.wipe(true);
                return Ok(());
            }

            self.insert(key, value);
            Ok(())
        }
    };
}
macro_rules! fill_set {
    () => {
        fn add(&mut self, value: T) -> Result<(), PakError> {
            #[cfg(feature = "zeroize")]
            if self.contains(&value) {
                let mut value = value;
                value.wipe(true);
                return Ok(());
            }

            self.insert(value);
            Ok(())
        }
    };
}
impl<K: Pak + Ord, V: Pak> Fill<Pair<K, V>> for BTreeMap<K, V> {
    fn reserve(&mut self, _: usize) -> Result<(), PakError> {
        Ok(())
    }

    fill_map!();
}
impl<T: Pak + Ord> Fill<T> for BTreeSet<T> {
    fn reserve(&mut self, _: usize) -> Result<(), PakError> {
        Ok(())
    }

    fill_set!();
}

pub enum Sorted<T, B> {
    Rows(Vec<T>),
    Tree(B),
}
impl<T, B: Tree<T>> Sorted<T, B> {
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Rows(rows) => rows.is_empty(),
            Self::Tree(tree) => tree.is_empty(),
        }
    }

    pub fn tree(self) -> B {
        match self {
            Self::Rows(rows) => B::build(rows),
            Self::Tree(tree) => tree,
        }
    }

    pub fn wipe(&mut self, secret: bool) {
        match self {
            Self::Rows(_) => {}
            Self::Tree(tree) => tree.wipe(secret),
        }
    }
}
impl<T, B: Tree<T>> Fill<T> for Sorted<T, B> {
    fn reserve(&mut self, count: usize) -> Result<(), PakError> {
        // The list would keep the bytes of a secret that moved on to the tree.
        if cfg!(feature = "zeroize") || count < 3 {
            return Ok(());
        }

        let mut rows = Vec::new();
        Fill::reserve(&mut rows, count)?;
        *self = Self::Rows(rows);
        Ok(())
    }

    #[inline]
    fn add(&mut self, row: T) -> Result<(), PakError> {
        let rows = match self {
            Self::Rows(rows) => rows,
            Self::Tree(tree) => return tree.add(row),
        };

        if rows.last().is_none_or(|last| B::before(last, &row)) {
            return rows.add(row);
        }

        let mut tree = B::build(mem::take(rows));
        tree.add(row)?;
        *self = Self::Tree(tree);
        Ok(())
    }
}

pub trait Tree<T>: Pak + Fill<T> {
    /// std sorts a set with `<`. A type with a derived `PartialOrd` and its own `Ord` can end up in the
    /// wrong order or make std panic, so ask both.
    fn before(row: &T, next: &T) -> bool;

    fn build(rows: Vec<T>) -> Self;

    fn is_empty(&self) -> bool;
}
impl<K: Pak + Ord, V: Pak> Tree<Pair<K, V>> for BTreeMap<K, V> {
    fn before(row: &Pair<K, V>, next: &Pair<K, V>) -> bool {
        next.0.cmp(&row.0).is_gt() && next.0 != row.0
    }

    fn build(rows: Vec<Pair<K, V>>) -> Self {
        rows.into_iter()
            .map(|Pair(key, value)| (key, value))
            .collect()
    }

    fn is_empty(&self) -> bool {
        self.is_empty()
    }
}
impl<T: Pak + Ord> Tree<T> for BTreeSet<T> {
    fn before(row: &T, next: &T) -> bool {
        next.cmp(row).is_gt() && next > row && next != row
    }

    fn build(rows: Vec<T>) -> Self {
        rows.into_iter().collect()
    }

    fn is_empty(&self) -> bool {
        self.is_empty()
    }
}
#[cfg(feature = "std")]
impl<K: Pak + Eq + Hash, V: Pak, H: BuildHasher> Fill<Pair<K, V>> for HashMap<K, V, H> {
    fn reserve(&mut self, count: usize) -> Result<(), PakError> {
        match self.try_reserve(count) {
            Ok(()) => Ok(()),
            Err(error) => Err(crate::PakReason::Allocation { count, error }.into()),
        }
    }

    fill_map!();
}
#[cfg(feature = "std")]
impl<T: Pak + Eq + Hash, H: BuildHasher> Fill<T> for HashSet<T, H> {
    fn reserve(&mut self, count: usize) -> Result<(), PakError> {
        match self.try_reserve(count) {
            Ok(()) => Ok(()),
            Err(error) => Err(crate::PakReason::Allocation { count, error }.into()),
        }
    }

    fill_set!();
}
