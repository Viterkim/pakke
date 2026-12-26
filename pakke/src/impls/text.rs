use super::boxes::shared_size;
#[cfg(feature = "arrayvec")]
use crate::within;
use crate::{
    Encode, Failed, GetMax, Held, MaxLen, Most, Pak, PakError, Reader, Shape, Sink, Slots, Source,
    Walk, length_of, sealed::Sealed,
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

const ANY: usize = shared_size::<u8>(16);

macro_rules! text {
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
    (@send $ty:ty, $label:expr, $inline:expr, $(const $n:ident)?, $(($kind:ident))?, { $($more:tt)* }) => {
        impl $(<const $n: usize>)? Encode for $ty {
            type Bytes = Vec<u8>;

            const INLINE: usize = $inline;
            const STACK: usize = 0;
            const SLOTS: Slots = Slots::TEXT;
            const MOST: Most = Most::limited(Self::HELD, usize::MAX);

            fn wire_shape(shape: &mut impl Shape) {
                shape.leaf(format_args!($label $(, $n)?));
            }

            fn columns(walk: &mut dyn Walk) {
                walk.text();
            }

            #[inline]
            fn initial_capacity(&self) -> usize {
                let length = self.max_len_count();
                length + length_of(length as u64)
            }

            #[cfg_attr(fast, inline(always))]
            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                sink.text(text!(@text self $(, $kind)?))
            }

            $($more)*

            through!(encode);
        }
        impl $(<const $n: usize>)? Sealed for $ty {}
        impl $(<const $n: usize>)? MaxLen for $ty {
            const UNIT: &'static str = "bytes";
            const HELD: Held = Held {
                $(room: $n,)?
                ..Held::TEXT
            };

            #[inline]
            fn max_len_count(&self) -> usize {
                text!(@len self $(, $kind)?)
            }

            fn count_in(reader: &mut Reader<'_>) -> Result<usize, PakError> {
                reader.length()
            }
        }
    };
    ($ty:ty, $label:expr, $inline:expr, $(const $n:ident,)? |$text:ident| $convert:expr, |$value:ident| $wipe:expr $(, $kind:ident)?) => {
        text!(@send $ty, $label, $inline, $(const $n)?, $(($kind))?, {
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
                let empty: Result<Self, Failed> = $convert;
                empty.ok()
            }
        });
        impl $(<const $n: usize>)? Pak for $ty {
            #[cfg_attr(fast, inline(always))]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                Self::get_max(source, usize::MAX)
            }

            through!(decode);
        }
        impl $(<const $n: usize>)? GetMax for $ty {
            #[cfg_attr(fast, inline(always))]
            fn get_max<'a, S: Source<'a>>(source: &mut S, max: usize) -> Result<Self, Failed> {
                let $text = source.text(max$(.min($n))?)?;
                $(source.check(within($text.len(), $n, "bytes"))?;)?
                $convert
            }
        }
    };
}
text!(String, "String", ANY, |text| Ok(text.into()), |value| {
    value.zeroize()
});
text!(Box<str>, "Box<str>", ANY, |text| Ok(text.into()), |value| {
    value.zeroize()
});
text!(
    Cow<'_, str>,
    "Cow<str>",
    ANY,
    |text| Ok(Cow::Owned(text.into())),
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
    ANY,
    |text| Ok(text.into()),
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
    ANY,
    |text| Ok(Path::new(text).into()),
    |value| mem::replace(value, PathBuf::new().into_boxed_path())
        .into_path_buf()
        .wipe(true),
    path
);
#[cfg(feature = "arrayvec")]
text!(ArrayString<N>, "ArrayString<{}>", size_of::<Self>(), const N, |text| Ok({
    let mut value = Self::new();
    let _ = value.try_push_str(text);
    value
}), |value| {
    value.as_mut_str().zeroize();
    value.clear();
});
text!(Rc<str>, "Rc<str>", ANY, |text| Ok(text.into()), |value| {
    if let Some(text) = Self::get_mut(value) {
        text.zeroize();
    }
});
#[cfg(target_has_atomic = "ptr")]
text!(Arc<str>, "Arc<str>", ANY, |text| Ok(text.into()), |value| {
    if let Some(text) = Self::get_mut(value) {
        text.zeroize();
    }
});

text!(@send &str, "String", ANY, , , {
    const BORROWS: bool = true;
    const SENT_ONLY: bool = true;

    fn name() -> &'static str {
        String::name()
    }
});
#[cfg(feature = "std")]
text!(@send &Path, "PathBuf", ANY, , (path), {
    const BORROWS: bool = true;
    const SENT_ONLY: bool = true;

    fn name() -> &'static str {
        PathBuf::name()
    }
});
