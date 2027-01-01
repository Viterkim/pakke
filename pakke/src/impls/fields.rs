use crate::{Encode, Failed, Most, Pak, PakError, Shape, Sink, Slots, Source, Walk};
use alloc::vec::Vec;
#[cfg(feature = "zeroize")]
use core::mem;
use core::{
    cmp::{Ordering, Reverse},
    marker::PhantomData,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    num::Wrapping,
    ops::{Bound, Range, RangeBounds, RangeInclusive},
    time::Duration,
};
#[cfg(feature = "std")]
use std::time::{SystemTime, UNIX_EPOCH};

macro_rules! fields {
    (
        $label:literal, $type:ident $(<$param:ident>)?, |$value:ident| {
            $($name:ident: $ty:ty = $get:expr),+ $(,)?
        }
        $(skip($skipped:ty))? $(check $check:block)? $(unsignable $why:literal)?
        $(wipe |$wiped:ident, $secret:ident| $wipe:block)?
        => $build:expr
    ) => {
        impl $(<$param: $crate::Encode>)? $crate::Encode for $type $(<$param>)? {
            type Bytes = sent_bytes!($(<$ty as $crate::Encode>::Bytes),+);

            const SHOWS: bool = $(<$ty as $crate::Encode>::SHOWS)||+;
            const INLINE: usize = $crate::struct_size::<Self>(&[$(<$ty>::INLINE,)+ $(<$skipped>::INLINE)?]);
            const STACK: usize = $crate::stack_size(Self::INLINE, &[$(<$ty>::STACK),+]);
            const SLOTS: $crate::Slots = $crate::Slots::sum(&[$(<$ty>::SLOTS),+]);
            const MOST: $crate::Most = $crate::Most::fields([$(<$ty>::MOST),+]);
            const BORROWS: bool = $(<$ty>::BORROWS)||+;
            const ALIGN: usize = $crate::alignment::<Self>(&[$(<$ty>::ALIGN),+]);

            $(
                #[cfg(feature = "zeroize")]
                fn wipe(&mut self, $secret: bool) {
                    let $wiped = self;
                    $wipe
                }
            )?

            fn wire_shape(shape: &mut impl $crate::Shape) {
                shape.record("struct", $label, &[]);
                $(shape.field::<$ty>(stringify!($name), None);)+
            }

            fn columns(walk: &mut dyn $crate::Walk) {
                walk.fields(stringify!($type), &[$((stringify!($name), <$ty>::columns)),+]);
            }

            #[cfg_attr(fast, inline(always))]
            fn put_in<S: $crate::Sink>(&self, sink: &mut S) -> Result<(), $crate::PakError> {
                let $value = self;
                $($check)?
                $(sink.unsignable(|| $crate::PakError::new($why))?;)?

                $(
                    if let Err(error) = <$ty as $crate::Encode>::put_in($get, sink) {
                        return Err(error.in_field(stringify!($type), stringify!($name)));
                    }
                )+
                Ok(())
            }

            encode_data!();
        }
        impl $(<$param: $crate::Pak>)? $crate::Pak for $type $(<$param>)? {
            fn parts(parts: &mut impl $crate::Parts) {
                $(parts.part::<$ty>();)+
            }

            #[cfg_attr(fast, inline(always))]
            fn get_from<'a, S: $crate::Source<'a>>(source: &mut S) -> Result<Self, $crate::Failed> {
                $(let mut $name;)+
                let guards = ($({
                    $name = match <$ty as $crate::Pak>::get_from(source) {
                        Ok(value) => value,
                        Err(_) => return Err(source.blame(stringify!($type), stringify!($name))),
                    };
                    $crate::Guard::new(&mut $name, $crate::Encode::wipe, source.is_secret())
                },)+);

                core::mem::forget(guards);
                source.check($build)
            }

            decode_data!();
        }
    };
}

fields!("std::Duration", Duration, |duration| {
    seconds: u64 = &duration.as_secs(),
    nanos: u32 = &duration.subsec_nanos(),
} => {
    if nanos < 1_000_000_000 {
        Ok(Self::new(seconds, nanos))
    } else {
        Err(PakError::invalid("nanoseconds must be less than a second", Some(nanos.into())))
    }
});

#[cfg(feature = "std")]
fields!("std::SystemTime", SystemTime, |time| {
    before: bool = &(*time < UNIX_EPOCH),
    offset: Duration = &time.duration_since(UNIX_EPOCH).unwrap_or_else(|error| error.duration()),
} unsignable "Windows rounds SystemTime, so the bytes to sign can differ across platforms. Sign the Duration since UNIX_EPOCH" => {
    let time = if before {
        UNIX_EPOCH.checked_sub(offset)
    } else {
        UNIX_EPOCH.checked_add(offset)
    };

    time.ok_or_else(|| PakError::invalid("time is out of range", Some(offset.as_secs())))
});

fields!("std::SocketAddrV4", SocketAddrV4, |addr| {
    ip: Ipv4Addr = addr.ip(),
    port: u16 = &addr.port(),
} => Ok(Self::new(ip, port)));

fields!("std::SocketAddrV6", SocketAddrV6, |addr| {
    ip: Ipv6Addr = addr.ip(),
    port: u16 = &addr.port(),
    flowinfo: u32 = &addr.flowinfo(),
    scope_id: u32 = &addr.scope_id(),
} => Ok(Self::new(ip, port, flowinfo, scope_id)));

impl Encode for SocketAddr {
    type Bytes = Vec<u8>;

    const INLINE: usize = size_of::<Self>();
    const MOST: Most = Most::variants([SocketAddrV4::MOST, SocketAddrV6::MOST]);
    const STACK: usize = 0;
    const SLOTS: Slots = Slots::variants(2, 2);

    fn wire_shape(shape: &mut impl Shape) {
        shape.leaf(format_args!("SocketAddr"));
    }

    fn columns(walk: &mut dyn Walk) {
        walk.variants(
            2,
            &[
                (0, SocketAddrV4::SLOTS, SocketAddrV4::columns),
                (1, SocketAddrV6::SLOTS, SocketAddrV6::columns),
            ],
        );
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        if sink.is_counted(const { Self::MOST.bytes }) {
            return Ok(());
        }
        match self {
            Self::V4(addr) => sink.variant::<2, 2>(0, 0, addr),
            Self::V6(addr) => sink.variant::<2, 2>(1, 1, addr),
        }
    }

    encode_data!();
}
impl Pak for SocketAddr {
    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        match source.tag::<2, 2>()? {
            0 => source.variant(0).map(Self::V4),
            1 => source.variant(1).map(Self::V6),
            tag => Err(source.fail(PakError::variant::<Self>(tag))),
        }
    }

    decode_data!();
}

fields!("std::Range", Range<T>, |range| {
    start: T = &range.start,
    end: T = &range.end,
} wipe |range, secret| {
    range.start.wipe(secret);
    range.end.wipe(secret);
} => Ok(start..end));

fields!("std::RangeInclusive", RangeInclusive<T>, |range| {
    start: T = range.start(),
    end: T = range.end(),
} skip(bool) check {
    if let Bound::Excluded(_) = range.end_bound() {
        return Err(PakError::new("cannot encode an exhausted RangeInclusive"));
    }
} wipe |range, secret| {
    if let (Some(start), Some(end)) = (T::empty(), T::empty()) {
        let (mut start, mut end) = mem::replace(range, start..=end).into_inner();
        start.wipe(secret);
        end.wipe(secret);
    }
} => Ok(start..=end));

fields!("std::Wrapping", Wrapping<T>, |wrapper| {
    value: T = &wrapper.0,
} wipe |wrapper, secret| {
    wrapper.0.wipe(secret);
} => Ok(Self(value)));

fields!("std::Reverse", Reverse<T>, |wrapper| {
    value: T = &wrapper.0,
} wipe |wrapper, secret| {
    wrapper.0.wipe(secret);
} => Ok(Self(value)));

impl<T: ?Sized> Encode for PhantomData<T> {
    type Bytes = Vec<u8>;

    const INLINE: usize = 0;
    const MOST: Most = Most::NOTHING;
    const STACK: usize = 0;
    const SLOTS: Slots = Slots::NONE;

    fn wire_shape(shape: &mut impl Shape) {
        shape.phantom::<T>();
    }

    fn columns(_: &mut dyn Walk) {}

    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, _: &mut S) -> Result<(), PakError> {
        Ok(())
    }

    encode_data!();
}
impl<T: ?Sized> Pak for PhantomData<T> {
    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(_: &mut S) -> Result<Self, Failed> {
        Ok(PhantomData)
    }

    decode_data!();
}

impl Encode for Ordering {
    type Bytes = Vec<u8>;

    const INLINE: usize = 1;
    const MOST: Most = Most::number(1);
    const STACK: usize = 0;
    const SLOTS: Slots = Slots::variants(3, 0);

    fn wire_shape(shape: &mut impl Shape) {
        shape.unit_variants("std::Ordering", &[], &["Less", "Equal", "Greater"]);
    }

    fn columns(walk: &mut dyn Walk) {
        walk.variants(3, &[]);
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        sink.tag::<3, 0>(match self {
            Self::Less => 0,
            Self::Equal => 1,
            Self::Greater => 2,
        });
        Ok(())
    }

    encode_data!();
}
impl Pak for Ordering {
    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        match source.tag::<3, 0>()? {
            0 => Ok(Self::Less),
            1 => Ok(Self::Equal),
            2 => Ok(Self::Greater),
            tag => Err(source.fail(PakError::variant::<Self>(tag))),
        }
    }

    decode_data!();
}
