use super::boxes::shared_size;
#[cfg(feature = "arrayvec")]
use crate::within;
use crate::{
    Encode, Failed, Held, Holds, Most, Pak, PakError, Place, Shape, Sink, Slots, Source, Walk,
    Weight, length_of,
};
#[cfg(target_has_atomic = "ptr")]
use alloc::sync::Arc;
use alloc::{borrow::Cow, boxed::Box, rc::Rc, string::String, vec::Vec};
#[cfg(feature = "arrayvec")]
use arrayvec::ArrayString;
#[cfg(all(feature = "zeroize", feature = "std"))]
use core::mem;
#[cfg(feature = "std")]
use std::path::{Path, PathBuf};
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

const TEXT_SIZE: usize = shared_size::<u8>(16);

macro_rules! text {
    (@room) => {
        usize::MAX
    };
    (@room $n:ident) => {
        $n
    };
    (@len $value:ident) => {
        $value.len()
    };
    (@len $value:ident, path) => {
        $value.as_os_str().len()
    };
    (@text $value:ident) => {
        $value
    };
    (@text $value:ident, path) => {
        $value
            .to_str()
            .ok_or_else(|| PakError::new("path isn't valid UTF8"))?
    };
    (@read $source:ident) => {
        $source.text()
    };
    (@read $source:ident, $n:ident) => {
        $source.text().and_then(|text| {
            // `same_program::decode` skips max_len, so check the ArrayString capacity here.
            $source.check(within(text.len(), $n, "bytes"))?;
            Ok(text)
        })
    };
    (
        @send $ty:ty, $label:expr, $inline:expr;
        $(const $n:ident;)? $(($kind:ident))? { $($more:tt)* }
    ) => {
        impl $(<const $n: usize>)? Encode for $ty {
            type Bytes = Vec<u8>;

            const INLINE: usize = $inline;
            const STACK: usize = 0;
            const SLOTS: Slots = Slots::TEXT;
            const MOST: Most = Most::container(&Self::PLACE, &Self::HELD);
            const PLACE: Place = Place {
                holds: Holds::Text { room: text!(@room $($n)?) },
                parts: &[],
            };
            const HELD: Held = Held::parts(&[]);

            fn wire_shape(shape: &mut impl Shape) {
                shape.leaf(format_args!($label $(, $n)?));
            }

            fn columns(walk: &mut dyn Walk) {
                walk.text();
            }

            #[inline]
            fn weigh(&self, weight: &mut Weight) {
                weight.text(text!(@len self $(, $kind)?));
            }

            #[inline]
            fn initial_capacity(&self) -> usize {
                let length = text!(@len self $(, $kind)?);
                length + length_of(length as u64)
            }

            #[cfg_attr(fast, inline(always))]
            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                sink.text(text!(@text self $(, $kind)?), text!(@room $($n)?))
            }

            $($more)*

            encode_data!();
        }
    };
    (
        $ty:ty, $label:expr, $inline:expr, $(const $n:ident,)?
        |$text:ident| $convert:expr, |$value:ident| $wipe:expr $(, $kind:ident)?
    ) => {
        text!(@send $ty, $label, $inline; $(const $n;)? $(($kind))? {
            #[cfg(feature = "zeroize")]
            fn wipe(&mut self, secret: bool) {
                if secret {
                    let $value = self;
                    $wipe
                }
            }

            #[cfg(feature = "zeroize")]
            fn empty() -> Option<Self> {
                let $text = "";
                Some($convert)
            }
        });
        impl $(<const $n: usize>)? Pak for $ty {
            #[cfg_attr(fast, inline(always))]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                let $text = text!(@read source $(, $n)?)?;
                Ok($convert)
            }

            decode_data!();
        }
    };
}
text!(String, "String", TEXT_SIZE, |text| text.into(), |value| {
    value.zeroize()
});
text!(
    Box<str>,
    "Box<str>",
    TEXT_SIZE,
    |text| text.into(),
    |value| value.zeroize()
);
text!(
    Cow<'_, str>,
    "Cow<str>",
    TEXT_SIZE,
    |text| Cow::Owned(text.into()),
    |value| {
        if let Cow::Owned(text) = value {
            text.zeroize();
        }
    }
);
#[cfg(feature = "std")]
text!(
    PathBuf,
    "PathBuf",
    TEXT_SIZE,
    |text| text.into(),
    |value| {
        mem::take(value)
            .into_os_string()
            .into_encoded_bytes()
            .zeroize();
    },
    path
);
#[cfg(feature = "std")]
text!(
    Box<Path>,
    "Box<Path>",
    TEXT_SIZE,
    |text| Path::new(text).into(),
    |value| mem::replace(value, PathBuf::new().into_boxed_path())
        .into_path_buf()
        .wipe(true),
    path
);
#[cfg(feature = "arrayvec")]
text!(ArrayString<N>, "ArrayString<{}>", size_of::<Self>(), const N, |text| {
    let mut value = Self::new();
    let _ = value.try_push_str(text);
    value
}, |value| {
    value.as_mut_str().zeroize();
    value.clear();
});
text!(Rc<str>, "Rc<str>", TEXT_SIZE, |text| text.into(), |value| {
    if let Some(text) = Self::get_mut(value) {
        text.zeroize();
    }
});
#[cfg(target_has_atomic = "ptr")]
text!(
    Arc<str>,
    "Arc<str>",
    TEXT_SIZE,
    |text| text.into(),
    |value| {
        if let Some(text) = Self::get_mut(value) {
            text.zeroize();
        }
    }
);

text!(@send &str, "String", TEXT_SIZE; {
    const BORROWS: bool = true;
    const SENT_ONLY: bool = true;

    fn name() -> &'static str {
        String::name()
    }
});
#[cfg(feature = "std")]
text!(@send &Path, "PathBuf", TEXT_SIZE; (path) {
    const BORROWS: bool = true;
    const SENT_ONLY: bool = true;

    fn name() -> &'static str {
        PathBuf::name()
    }
});
