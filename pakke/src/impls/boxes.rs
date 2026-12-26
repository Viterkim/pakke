use crate::{
    Encode, Failed, Most, Pak, PakError, Parts, Shape, Sink, Slots, Source, Walk, table::Group,
};
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc;
use alloc::{boxed::Box, rc::Rc};

macro_rules! boxes {
    ($ptr:ident, |$value:ident| $inner:expr) => {
        impl<T: Encode> Encode for $ptr<T> {
            type Bytes = T::Bytes;

            const SHOWS: bool = T::SHOWS;
            const INLINE: usize = shared_size::<T>(8);
            const MAX_BYTES: usize = T::MAX_BYTES;
            const MAX_ITEMS: usize = T::MAX_ITEMS;
            const MOST: Most = T::MOST.with_memory(crate::slot::<T>()).inside();
            const SLOTS: Slots = Slots::GROUP;

            #[cfg(feature = "zeroize")]
            fn wipe(&mut self, secret: bool) {
                let $value = self;
                if let Some(value) = $inner {
                    value.wipe(secret);
                }
            }

            fn wire_shape(shape: &mut impl Shape) {
                shape.container(format_args!("{}", stringify!($ptr)));
                shape.item::<T>("item");
            }

            #[cfg(feature = "zeroize")]
            fn empty() -> Option<Self> {
                T::empty().map(Self::new)
            }

            fn columns(walk: &mut dyn Walk) {
                walk.repeat(1, Group::boxed::<T>());
            }

            #[inline]
            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                sink.boxed::<T>(self)
            }

            through!(encode);
        }
        impl<T: Pak> Pak for $ptr<T> {
            fn parts(parts: &mut impl Parts) {
                parts.part::<T>();
            }

            #[inline]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                source.boxed().map(Self::new)
            }

            through!(decode);
        }
    };
}
boxes!(Box, |value| Some(value.as_mut()));
boxes!(Rc, |value| Rc::get_mut(value));
#[cfg(target_has_atomic = "ptr")]
boxes!(Arc, |value| Arc::get_mut(value));

/// The counts and padding of an `Arc`. A `Box` or a `Vec` needs less, but it has the same shape, so it
/// has to count the same or the message ends in fewer zeros.
pub const fn shared_size<T: Encode>(pointer: usize) -> usize {
    pointer + crate::align_size(2 * 8, T::ALIGN) + 8
}
