use crate::{
    Encode, Failed, Held, Holds, MessageMax, Most, Pak, PakError, Part, Parts, Place, Shape, Sink,
    Slots, Source, Walk, Weight, limits::part, table::Group,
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
            const MOST: Most = Most::container(&Self::PLACE, &Self::HELD);
            const PLACE: Place = Place {
                holds: Holds::Pointer,
                parts: &[(Part::Inside, &T::PLACE)],
            };
            const HELD: Held = Held::pointer(crate::slot::<T>(), &[&T::HELD]);
            const SLOTS: Slots = Slots::GROUP;

            #[inline]
            fn weigh(&self, weight: &mut Weight) {
                T::weigh(self, weight);
            }

            #[inline]
            fn message_max(&self) -> MessageMax {
                T::message_max(self)
            }

            #[inline]
            fn message_max_in(bytes: &[u8]) -> MessageMax {
                T::message_max_in(bytes)
            }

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
                part!(Self, T, Part::Inside, sink, sink.boxed::<T>(self))
            }

            encode_data!();
        }
        impl<T: Pak> Pak for $ptr<T> {
            fn parts(parts: &mut impl Parts) {
                parts.part::<T>();
            }

            #[inline]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                part!(Self, T, Part::Inside, source, source.boxed()).map(Self::new)
            }

            decode_data!();
        }
    };
}
boxes!(Box, |value| Some(value.as_mut()));
boxes!(Rc, |value| Rc::get_mut(value));
#[cfg(target_has_atomic = "ptr")]
boxes!(Arc, |value| Arc::get_mut(value));

// Include Arc's refcounts even for Box and Vec or the same shape can get different padding.
pub const fn shared_size<T: Encode>(pointer: usize) -> usize {
    pointer + crate::align_size(2 * 8, T::ALIGN) + 8
}
