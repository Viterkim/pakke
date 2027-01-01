use crate::{
    Encode, Entry, Failed, Fill, Guard, Held, Holds, Most, Pak, PakError, Part, Parts, Place,
    Shape, Sink, Slots, Source, Walk, Weight, alignment,
    limits::part,
    slot, stack_size, struct_size,
    table::{
        Group,
        write::{At, Table},
    },
};
#[cfg(feature = "std")]
use crate::{PakReason, opaque_size};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    vec::Vec,
};
use core::mem;
#[cfg(feature = "std")]
use core::{
    convert::identity,
    hash::{BuildHasher, Hash},
    marker::PhantomData,
};
#[cfg(feature = "std")]
use std::collections::{HashMap, HashSet};

pub struct Pair<K, V>(K, V);
impl<K: Encode, V: Encode> Encode for Pair<K, V> {
    type Bytes = sent_bytes!(K::Bytes, V::Bytes);

    const SHOWS: bool = K::SHOWS || V::SHOWS;
    const INLINE: usize = struct_size::<Self>(&[K::INLINE, V::INLINE]);
    const STACK: usize = stack_size(Self::INLINE, &[K::STACK, V::STACK]);
    const SLOTS: Slots = Slots::sum(&[K::SLOTS, V::SLOTS]);
    const MOST: Most = Most::container(&Self::PLACE, &Self::HELD);
    const PLACE: Place = Place {
        holds: Holds::Row,
        parts: &[(Part::Key, &K::PLACE), (Part::Value, &V::PLACE)],
    };
    const HELD: Held = Held::parts(&[&K::HELD, &V::HELD]);
    const BORROWS: bool = K::BORROWS || V::BORROWS;
    const ALIGN: usize = alignment::<Self>(&[K::ALIGN, V::ALIGN]);

    fn columns(walk: &mut dyn Walk) {
        walk.fields("map", &[("key", K::columns), ("value", V::columns)]);
    }

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        put_pair(&self.0, &self.1, sink)
    }

    encode_data!();
}
impl<K: Pak, V: Pak> Pak for Pair<K, V> {
    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        let Ok(mut key) = part!(Self, K, Part::Key, source, K::get_from(source)) else {
            return Err(source.blame("map", "key"));
        };
        let guard = Guard::new(&mut key, Encode::wipe, source.is_secret());

        let Ok(value) = part!(Self, V, Part::Value, source, V::get_from(source)) else {
            return Err(source.blame("map", "value"));
        };

        guard.disarm();
        Ok(Self(key, value))
    }

    decode_data!();
}

impl<K: Encode, V: Encode> Entry for (&K, &V) {
    type Row = Pair<K, V>;

    #[cfg_attr(fast, inline(always))]
    fn put_entry(self, sink: &mut impl Sink) -> Result<(), PakError> {
        put_pair(self.0, self.1, sink)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_row(self, table: &mut Table, at: At<'_>) -> Result<(), PakError> {
        let mut row = table.next(Self::Row::SLOTS, at);
        put_pair(self.0, self.1, &mut row)
    }
}

#[cfg_attr(fast, inline(always))]
fn put_pair<K: Encode, V: Encode, S: Sink>(
    key: &K,
    value: &V,
    sink: &mut S,
) -> Result<(), PakError> {
    part!(Pair<K, V>, K, Part::Key, sink, key.put_in(sink))
        .map_err(|error| error.in_field("map", "key"))?;
    part!(Pair<K, V>, V, Part::Value, sink, value.put_in(sink))
        .map_err(|error| error.in_field("map", "value"))
}

const fn entry_size<T: Encode>() -> usize {
    slot::<T>().saturating_mul(3).saturating_add(8)
}

const fn initial_size<T: Encode>() -> usize {
    slot::<T>().saturating_mul(11).saturating_add(128)
}

#[cfg(feature = "std")]
const fn hash_table_size<H>() -> usize {
    let size = opaque_size::<H>();
    if size > 32 {
        32usize.saturating_add(size)
    } else {
        64
    }
}

#[cfg(feature = "std")]
#[cold]
fn random_order<H>(_: PhantomData<H>) -> PakError {
    PakError::new(
        "HashMap and HashSet iteration order can vary between runs. For consistent bytes to sign, use a BTreeMap or BTreeSet",
    )
}

#[cold]
fn duplicate(name: &str) -> PakError {
    PakError::new(format!(
        "two {name}s are the same, so decoding would discard one entry"
    ))
}

macro_rules! map {
    (
        $ty:ident<$($param:ident),+ $(; $hasher:ident)?>, $inline:expr, $row:ty,
        $($bound:path),+;
        fill $new:expr, $wipe_on_error:expr, $finish:expr;
        items { $key_name:literal $part:path: $key:ident $(, $name:literal: $item:ident)? }
        wipe |$value:ident, $secret:ident| $wipe:expr $(,)?
    ) => {
        impl<$($param: Encode,)+ $($hasher)?> Encode for $ty<$($param,)+ $($hasher)?>
        where
            $key: $($bound +)+,
            $($hasher: BuildHasher + Default,)?
        {
            type Bytes = sent_bytes!($($param::Bytes),+);

            const SHOWS: bool = $($param::SHOWS)||+;
            const INLINE: usize = $inline;
            const SLOTS: Slots = Slots::LIST;
            const MOST: Most = Most::container(&Self::PLACE, &Self::HELD);
            const PLACE: Place = Place {
                holds: Holds::Entries,
                parts: &[($part, &$key::PLACE) $(, (Part::Value, &$item::PLACE))?],
            };
            const HELD: Held = Held::map::<$row>(
                entry_size::<$row>(),
                initial_size::<$row>(),
                &[&$key::HELD $(, &$item::HELD)?],
            );

            fn weigh(&self, weight: &mut Weight) {
                weight.items += self.len();
                weight.has_more |= !self.is_empty();
            }

            #[cfg(feature = "zeroize")]
            fn wipe(&mut self, $secret: bool) {
                let $value = self;
                $wipe
            }

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!("{}", stringify!($ty)));
                shape.item::<$key>($key_name);
                $(shape.item::<$item>($name);)?
            }

            #[cfg(feature = "zeroize")]
            fn empty() -> Option<Self> {
                Some(Self::default())
            }

            fn columns(walk: &mut dyn Walk) {
                walk.list(Group::entries::<$row>(entry_size::<$row>()));
            }

            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                $(sink.unsignable(|| random_order(PhantomData::<$hasher>))?;)?
                if !self.is_empty() {
                    sink.charge(const { initial_size::<$row>() });
                }
                sink.entries(self.len(), self.iter(), const { entry_size::<$row>() })
            }

            encode_data!();
        }
        impl<$($param: Pak,)+ $($hasher)?> Pak for $ty<$($param,)+ $($hasher)?>
        where
            $key: $($bound +)+,
            $($hasher: BuildHasher + Default,)?
        {
            fn parts(parts: &mut impl Parts) {
                parts.part::<$key>();
                $(parts.part::<$item>();)?
            }

            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                let mut values = $new;
                let mut guard = Guard::new(&mut values, $wipe_on_error, source.is_secret());

                let size = const { entry_size::<$row>() };
                let count = source.fill::<$row, _>(&mut *guard, size)?;
                if !guard.is_empty() {
                    source.charge(const { initial_size::<$row>() })?;
                }
                guard.disarm();

                let mut values = $finish(values);
                if values.len() != count {
                    values.wipe(source.is_secret());
                    return Err(source.budget().fail(duplicate($key_name)));
                }
                Ok(values)
            }

            decode_data!();
        }
    };
}

map!(
    BTreeMap<K, V>, 64, Pair<K, V>, Ord;
    fill Sorted::Tree(Self::default()), Sorted::wipe, Sorted::tree;
    items { "key" Part::Key: K, "value": V }
    wipe |map, secret| {
        map.values_mut().for_each(|value| value.wipe(secret));
        for mut key in mem::take(map).into_keys() {
            key.wipe(secret);
        }
    },
);
map!(
    BTreeSet<T>, 64, T, Ord;
    fill Sorted::Tree(Self::default()), Sorted::wipe, Sorted::tree;
    items { "item" Part::Item: T }
    wipe |set, secret| {
        for mut value in mem::take(set) {
            value.wipe(secret);
        }
    },
);
#[cfg(feature = "std")]
map!(
    HashMap<K, V; H>, hash_table_size::<H>(), Pair<K, V>, Eq, Hash;
    fill Self::default(), Encode::wipe, identity;
    items { "key" Part::Key: K, "value": V }
    wipe |map, secret| {
        map.values_mut().for_each(|value| value.wipe(secret));
        for (mut key, _) in map.drain() {
            key.wipe(secret);
        }
    },
);
#[cfg(feature = "std")]
map!(
    HashSet<T; H>, hash_table_size::<H>(), T, Eq, Hash;
    fill Self::default(), Encode::wipe, identity;
    items { "item" Part::Item: T }
    wipe |set, secret| {
        for mut value in set.drain() {
            value.wipe(secret);
        }
    },
);

// Inserting a duplicate would drop the new key and the old value. Either can contain a secret.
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
        // After moving rows into the tree, the Vec can still contain secret bytes.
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
        // std sorts with `<`. `collect` can panic if PartialOrd and Ord disagree.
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
        self.try_reserve(count)
            .map_err(|error| PakReason::Allocation { count, error }.into())
    }

    fill_map!();
}
#[cfg(feature = "std")]
impl<T: Pak + Eq + Hash, H: BuildHasher> Fill<T> for HashSet<T, H> {
    fn reserve(&mut self, count: usize) -> Result<(), PakError> {
        self.try_reserve(count)
            .map_err(|error| PakReason::Allocation { count, error }.into())
    }

    fill_set!();
}
