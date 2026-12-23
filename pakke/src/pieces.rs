//! When the second key of a `[Key; 2]` is broken the first one has to be wiped. Only a handwritten type knows how
//! that goes for itself, and nobody tells a `[T; 2]` that its `T` has a `Zeroize`. The derive sees both, so it
//! spells the type out in these.

use crate::{Encode, Failed, Fill, Guard, Pak, Reader, Source, Wipe, impls::wrong_length, slot};
use alloc::{boxed::Box, vec::Vec};
use arrayvec::ArrayVec;
use core::marker::PhantomData;
use zeroize::Zeroize;

pub trait Piece {
    type Value: Pak;

    /// There's a handwritten type in it. Everything else already gets wiped where it's read.
    const OWN: bool;

    fn get(reader: &mut Reader<'_>, max: usize) -> Result<Self::Value, Failed>;

    fn zero(value: &mut Self::Value, secret: bool);
}

/// Something that only comes whole.
pub struct Whole<T>(PhantomData<T>);
impl<T: Pak + Wipe> Piece for Whole<T> {
    type Value = T;

    const OWN: bool = T::HANDWRITTEN;

    fn get(reader: &mut Reader<'_>, _: usize) -> Result<T, Failed> {
        T::get_from(reader)
    }

    fn zero(value: &mut T, secret: bool) {
        value.zero();
        value.wipe(secret);
    }
}

/// A `Vec`.
pub struct Many<P>(PhantomData<P>);
impl<P: Piece> Piece for Many<P> {
    type Value = Vec<P::Value>;

    const OWN: bool = P::OWN;

    fn get(reader: &mut Reader<'_>, max: usize) -> Result<Self::Value, Failed> {
        if !P::OWN {
            return reader.list(max, const { slot::<P::Value>() }, Self::zero);
        }

        let (count, packed) = reader.count(max)?;
        if count == 0 && !packed {
            return Ok(Vec::new());
        }
        reader.charge(const { slot::<P::Value>() }.saturating_mul(count))?;
        reader.deeper::<P::Value, _>(|reader| match packed {
            true => P::Value::get_list(reader, count, true, Self::zero),
            false => get_all::<P>(reader, count),
        })
    }

    fn zero(values: &mut Self::Value, secret: bool) {
        values.iter_mut().for_each(|value| P::zero(value, secret));
        values.clear();
        values.spare_capacity_mut().zeroize();
    }
}

/// A `Box<[T]>`.
pub struct Slice<P>(PhantomData<P>);
impl<P: Piece> Piece for Slice<P> {
    type Value = Box<[P::Value]>;

    const OWN: bool = P::OWN;

    fn get(reader: &mut Reader<'_>, max: usize) -> Result<Self::Value, Failed> {
        Many::<P>::get(reader, max).map(Vec::into_boxed_slice)
    }

    fn zero(values: &mut Self::Value, secret: bool) {
        values.iter_mut().for_each(|value| P::zero(value, secret));
        values.wipe(secret);
    }
}

/// An `Option`.
pub struct Maybe<P>(PhantomData<P>);
impl<P: Piece> Piece for Maybe<P> {
    type Value = Option<P::Value>;

    const OWN: bool = P::OWN;

    fn get(reader: &mut Reader<'_>, _: usize) -> Result<Self::Value, Failed> {
        // One that's there gets read by its own pieces, and it says itself what's wrong with the byte in front.
        match reader.rest.first() {
            Some(1) if P::OWN => {
                reader.tag::<2, 1>()?;
                P::get(reader, usize::MAX).map(Some)
            }
            _ => Self::Value::get_from(reader),
        }
    }

    fn zero(value: &mut Self::Value, secret: bool) {
        if let Some(value) = value {
            P::zero(value, secret);
        }
    }
}

impl<P: Piece, const N: usize> Piece for [P; N] {
    type Value = [P::Value; N];

    const OWN: bool = P::OWN;

    fn get(reader: &mut Reader<'_>, _: usize) -> Result<Self::Value, Failed> {
        if !P::OWN {
            return Self::Value::get_from(reader);
        }

        let mut values = get_all::<P>(reader, N)?;
        let array = values.drain(..).collect::<ArrayVec<_, N>>().into_inner();
        values.spare_capacity_mut().zeroize();
        array.map_err(|_| reader.fail(wrong_length()))
    }

    fn zero(values: &mut Self::Value, secret: bool) {
        values.iter_mut().for_each(|value| P::zero(value, secret));
    }
}

fn get_all<P: Piece>(reader: &mut Reader<'_>, count: usize) -> Result<Vec<P::Value>, Failed> {
    let mut values = Vec::new();
    reader.check(Fill::reserve(&mut values, count))?;

    let mut guard = Guard::new(&mut values, Many::<P>::zero, reader.is_secret());
    for _ in 0..count {
        let value = P::get(reader, usize::MAX)?;
        reader.check(Fill::add(&mut *guard, value))?;
    }
    guard.disarm();
    Ok(values)
}

macro_rules! tuple {
    ($(($($piece:ident:$index:tt),+)),* $(,)?) => { $(
        impl<$($piece: Piece),+> Piece for ($($piece,)+) {
            type Value = ($($piece::Value,)+);

            const OWN: bool = $($piece::OWN)||+;

            #[allow(non_snake_case)]
            fn get(reader: &mut Reader<'_>, _: usize) -> Result<Self::Value, Failed> {
                if !Self::OWN {
                    return Self::Value::get_from(reader);
                }

                $(let mut $piece;)+
                let guards = ($({
                    $piece = match $piece::get(reader, usize::MAX) {
                        Ok(value) => value,
                        Err(_) => return Err(reader.blame("tuple", stringify!($index))),
                    };
                    Guard::new(&mut $piece, $piece::zero, reader.is_secret())
                },)+);

                core::mem::forget(guards);
                Ok(($($piece,)+))
            }

            fn zero(value: &mut Self::Value, secret: bool) {
                $($piece::zero(&mut value.$index, secret);)+
            }
        }
    )* };
}
tuple!(
    (A:0),
    (A:0,B:1),
    (A:0,B:1,C:2),
    (A:0,B:1,C:2,D:3),
    (A:0,B:1,C:2,D:3,E:4),
    (A:0,B:1,C:2,D:3,E:4,F:5),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8,J:9),
);
