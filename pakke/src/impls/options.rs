use crate::{
    Encode, Failed, Guard, Held, MaxLen, Most, Pak, PakError, Parts, Shape, Sink, Slots, Source,
    TABLE_STACK, Walk, aggregate_size, alignment, sealed::Sealed, stack_size, struct_size,
    table::write, variant_stack,
};
use alloc::vec::Vec;
use core::convert::Infallible;

impl<T: Encode> Encode for Option<T> {
    type Bytes = T::Bytes;

    const SHOWS: bool = T::SHOWS;
    const INLINE: usize = aggregate_size::<Self>(2, &[&[T::INLINE]]);
    const STACK: usize = stack_size(Self::INLINE.saturating_add(TABLE_STACK), &[T::STACK]);
    const SLOTS: Slots = Slots::variants(2, 1);
    const MAX_BYTES: usize = T::MAX_BYTES.saturating_add(1);
    const MAX_ITEMS: usize = T::MAX_ITEMS;
    const MOST: Most = T::MOST.optional();
    const BORROWS: bool = T::BORROWS;
    const ALIGN: usize = alignment::<Self>(&[T::ALIGN]);

    #[cfg(feature = "zeroize")]
    fn wipe(&mut self, secret: bool) {
        if let Some(value) = self {
            value.wipe(secret);
        }
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.option::<T>();
    }

    #[cfg(feature = "zeroize")]
    fn empty() -> Option<Self> {
        Some(None)
    }

    fn columns(walk: &mut dyn Walk) {
        walk.variants(2, &[(1, T::SLOTS, T::columns)]);
    }

    fn initial_capacity(&self) -> usize {
        1 + self.as_ref().map_or(0, Encode::initial_capacity)
    }

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        match self {
            None => {
                sink.tag::<2, 1>(0);
                Ok(())
            }
            Some(value) => sink.variant::<2, 1>(1, 0, value),
        }
    }

    encode_data!();
}
impl<T: Pak> Pak for Option<T> {
    fn parts(parts: &mut impl Parts) {
        parts.part::<T>();
    }

    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        match source.tag::<2, 1>()? {
            0 => Ok(None),
            1 => source.variant(0).map(Some),
            tag => Err(source.fail(invalid_option_tag(tag))),
        }
    }

    decode_data!();
}

#[cold]
fn invalid_option_tag(tag: usize) -> PakError {
    PakError::invalid("an Option starts with 0 or 1", Some(tag as u64))
}

impl<T: Sealed> Sealed for Option<T> {}
impl<T: MaxLen> MaxLen for Option<T> {
    const HELD: Held = Held {
        options: T::HELD.options + 1,
        ..T::HELD
    };
}

impl<T: Encode, E: Encode> Encode for Result<T, E> {
    type Bytes = sent_bytes!(T::Bytes, E::Bytes);

    const SHOWS: bool = T::SHOWS || E::SHOWS;
    const INLINE: usize = aggregate_size::<Self>(2, &[&[T::INLINE], &[E::INLINE]]);
    const STACK: usize = variant_stack(
        Self::INLINE.saturating_add(TABLE_STACK),
        1,
        &[T::STACK, E::STACK],
    );
    const SLOTS: Slots = Slots::variants(2, 2);
    const MOST: Most = Most::variants([T::MOST, E::MOST]).inside();
    const BORROWS: bool = T::BORROWS || E::BORROWS;
    const ALIGN: usize = alignment::<Self>(&[T::ALIGN, E::ALIGN]);

    #[cfg(feature = "zeroize")]
    fn wipe(&mut self, secret: bool) {
        match self {
            Ok(value) => value.wipe(secret),
            Err(error) => error.wipe(secret),
        }
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.container(format_args!("Result"));
        shape.item::<T>("Ok");
        shape.item::<E>("Err");
    }

    fn columns(walk: &mut dyn Walk) {
        walk.variants(2, &[(0, T::SLOTS, T::columns), (1, E::SLOTS, E::columns)]);
    }

    fn initial_capacity(&self) -> usize {
        match self {
            Ok(value) => 1 + value.initial_capacity(),
            Err(error) => 1 + error.initial_capacity(),
        }
    }

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        match self {
            Ok(value) => sink.variant::<2, 2>(0, 0, value),
            Err(error) => sink.variant::<2, 2>(1, 1, error),
        }
    }

    encode_data!();
}
impl<T: Pak, E: Pak> Pak for Result<T, E> {
    fn parts(parts: &mut impl Parts) {
        parts.part::<T>();
        parts.part::<E>();
    }

    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        match source.tag::<2, 2>()? {
            0 => source.variant(0).map(Ok),
            1 => source.variant(1).map(Err),
            tag => Err(source.fail(PakError::invalid(
                "a Result starts with 0 or 1",
                Some(tag as u64),
            ))),
        }
    }

    decode_data!();
}

impl Encode for Infallible {
    type Bytes = Vec<u8>;

    const STACK: usize = 0;
    const MOST: Most = Most::NOTHING;
    const SLOTS: Slots = Slots::NONE;

    fn wire_shape(shape: &mut impl Shape) {
        shape.leaf(format_args!("Infallible"));
    }

    fn columns(_: &mut dyn Walk) {}

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, _: &mut S) -> Result<(), PakError> {
        match *self {}
    }

    encode_data!();
}
impl Pak for Infallible {
    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        Err(source.fail(PakError::empty_enum::<Self>()))
    }

    decode_data!();
}

impl Encode for () {
    type Bytes = Vec<u8>;

    const INLINE: usize = 0;
    const MOST: Most = Most::NOTHING;
    const STACK: usize = 0;
    const SLOTS: Slots = Slots::NONE;

    fn wire_shape(shape: &mut impl Shape) {
        shape.leaf(format_args!("()"));
    }

    fn columns(_: &mut dyn Walk) {}

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, _: &mut S) -> Result<(), PakError> {
        Ok(())
    }

    encode_data!();
}
impl Pak for () {
    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(_: &mut S) -> Result<Self, Failed> {
        Ok(())
    }

    decode_data!();
}

macro_rules! tuple {
    ($(($($ty:ident:$index:tt),+)),* $(,)?) => { $(
        impl<$($ty: Encode),+> Encode for ($($ty,)+) {
            type Bytes = sent_bytes!($($ty::Bytes),+);

            const SHOWS: bool = $($ty::SHOWS)||+;
            const INLINE: usize = struct_size::<Self>(&[$($ty::INLINE),+]);
            const STACK: usize = stack_size(Self::INLINE, &[$($ty::STACK),+]);
            const SLOTS: Slots = Slots::sum(&[$($ty::SLOTS),+]);
            const MOST: Most = Most::fields([$($ty::MOST),+]);
            const BORROWS: bool = $($ty::BORROWS)||+;
            const ALIGN: usize = alignment::<Self>(&[$($ty::ALIGN),+]);

            #[cfg(feature = "zeroize")]
            fn wipe(&mut self, secret: bool) {
                $(self.$index.wipe(secret);)+
            }

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!("tuple"));
                $(shape.item::<$ty>(stringify!($index));)+
            }

            fn empty() -> Option<Self> {
                Some(($($ty::empty()?,)+))
            }

            fn columns(walk: &mut dyn Walk) {
                walk.fields("tuple", &[$((stringify!($index), $ty::columns)),+]);
            }

            fn initial_capacity(&self) -> usize {
                0 $(+ self.$index.initial_capacity())+
            }

            #[cfg_attr(fast, inline(always))]
            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                $(
                    if let Err(error) = self.$index.put_in(sink) {
                        return Err(error.in_field("tuple", stringify!($index)));
                    }
                )+

                Ok(())
            }

            #[cfg_attr(fast, inline(always))]
            fn put_block<'v>(
                rows: impl Iterator<Item = &'v Self> + Clone,
                block: &mut write::Block<'_>,
            ) -> Result<(), PakError>
            where
                Self: 'v,
            {
                $(
                    if let Err(error) = $ty::put_block(rows.clone().map(|row| &row.$index), block) {
                        return Err(error.in_field("tuple", stringify!($index)));
                    }
                )+

                Ok(())
            }

            encode_data!();
        }
        impl<$($ty: Pak),+> Pak for ($($ty,)+) {
            fn parts(parts: &mut impl Parts) {
                $(parts.part::<$ty>();)+
            }

            #[allow(non_snake_case)]
            #[cfg_attr(fast, inline(always))]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                $(let mut $ty;)+
                let guards = ($({
                    $ty = match $ty::get_from(source) {
                        Ok(value) => value,
                        Err(_) => return Err(source.blame("tuple", stringify!($index))),
                    };
                    Guard::new(&mut $ty, Encode::wipe, source.is_secret())
                },)+);

                core::mem::forget(guards);
                Ok(($($ty,)+))
            }

            decode_data!();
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
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8,J:9,K:10),
    (A:0,B:1,C:2,D:3,E:4,F:5,G:6,H:7,I:8,J:9,K:10,L:11)
);
