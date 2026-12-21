use super::{Layout, Pack, Pak, PakError, Reader, Shape, Survey, Unpack, Writer, aggregate_size};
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
    ($type:ident, |$value:ident| { $($name:ident: $ty:ty = $get:expr),+ $(,)? }
        $(skip($skipped:ty))? $(check $check:block)? => $build:expr
    ) => {
        const INLINE: usize = aggregate_size::<Self>(&[&[$(<$ty>::INLINE,)+ $(<$skipped>::INLINE)?]]);
        const ROW: Layout = Layout::structure::<Self>(&[$(<$ty>::ROW),+]);

        fn wire_shape(shape: &mut impl Shape) {
            shape.record("struct", stringify!($type));
            $(
                shape.field::<$ty>(stringify!($name), None);
            )+
        }

        fn survey_row(&self, survey: &mut Survey<'_>) {
            let $value = self;
            $(<$ty>::survey_row($get, survey);)+
        }

        fn encode_row<const COLUMNS: bool>(
            &self,
            writer: &mut Writer,
            pack: &mut Pack<'_>,
        ) -> Result<(), PakError> {
            let $value = self;
            $($check)?
            $(
                let result = writer.write_field::<$ty, COLUMNS>($get, pack);
                $crate::field(result, stringify!($type), stringify!($name))?;
            )+
            Ok(())
        }

        fn decode_row<const COLUMNS: bool>(
            reader: &mut Reader<'_>,
            unpack: &mut Unpack<'_>,
        ) -> Result<Self, PakError> {
            $(
                let result = reader.read_field::<$ty, COLUMNS>(unpack);
                let $name = $crate::field(result, stringify!($type), stringify!($name))?;
            )+
            $build
        }

        fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
            self.encode_row::<false>(writer, &mut Pack::default())
        }

        fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
            Self::decode_row::<false>(reader, &mut Unpack::default())
        }
    };
}

impl Pak for Duration {
    fields!(Duration, |duration| {
        seconds: u64 = &duration.as_secs(),
        nanos: u32 = &duration.subsec_nanos(),
    } => {
        if nanos >= 1_000_000_000 {
            return Err(PakError::new("nanoseconds must be less than a second"));
        }

        Ok(Self::new(seconds, nanos))
    });
}

#[cfg(feature = "std")]
impl Pak for SystemTime {
    fields!(SystemTime, |time| {
        before: bool = &(*time < UNIX_EPOCH),
        offset: Duration = &time.duration_since(UNIX_EPOCH).unwrap_or_else(|error| error.duration()),
    } => {
        // Windows rounds this to 100 ns.
        let time = if before {
            UNIX_EPOCH.checked_sub(offset)
        } else {
            UNIX_EPOCH.checked_add(offset)
        };

        time.ok_or_else(|| PakError::new("time is out of range"))
    });
}

impl Pak for SocketAddrV4 {
    fields!(SocketAddrV4, |addr| {
        ip: Ipv4Addr = addr.ip(),
        port: u16 = &addr.port(),
    } => Ok(Self::new(ip, port)));
}

impl Pak for SocketAddrV6 {
    fields!(SocketAddrV6, |addr| {
        ip: Ipv6Addr = addr.ip(),
        port: u16 = &addr.port(),
        flowinfo: u32 = &addr.flowinfo(),
        scope_id: u32 = &addr.scope_id(),
    } => Ok(Self::new(ip, port, flowinfo, scope_id)));
}

impl Pak for SocketAddr {
    fn wire_shape(shape: &mut impl Shape) {
        shape.leaf(format_args!("SocketAddr"));
    }

    const INLINE: usize = size_of::<Self>();

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        match self {
            Self::V4(addr) => {
                writer.length(0);
                writer.write(addr)
            }
            Self::V6(addr) => {
                writer.length(1);
                writer.write(addr)
            }
        }
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        match reader.length()? {
            0 => reader.read().map(Self::V4),
            1 => reader.read().map(Self::V6),
            tag => Err(PakError::variant::<Self>(tag)),
        }
    }
}

impl<T: Pak> Pak for Range<T> {
    fields!(Range, |range| {
        start: T = &range.start,
        end: T = &range.end,
    } => Ok(start..end));
}

impl<T: Pak> Pak for RangeInclusive<T> {
    fields!(RangeInclusive, |range| {
        start: T = range.start(),
        end: T = range.end(),
    } skip(bool) check {
        if let Bound::Excluded(_) = range.end_bound() {
            return Err(PakError::new("cannot encode an exhausted RangeInclusive"));
        }
    } => Ok(start..=end));
}

impl<T: Pak> Pak for Wrapping<T> {
    fields!(Wrapping, |wrapper| { value: T = &wrapper.0 } => Ok(Self(value)));
}

impl<T: Pak> Pak for Reverse<T> {
    fields!(Reverse, |wrapper| { value: T = &wrapper.0 } => Ok(Self(value)));
}

impl<T: ?Sized> Pak for PhantomData<T> {
    fn wire_shape(shape: &mut impl Shape) {
        shape.leaf(format_args!("PhantomData"));
    }

    fn encode_data(&self, _: &mut Writer) -> Result<(), PakError> {
        Ok(())
    }

    fn decode_data(_: &mut Reader<'_>) -> Result<Self, PakError> {
        Ok(PhantomData)
    }
}

impl Pak for Ordering {
    const INLINE: usize = 1;
    const ROW: Layout = Layout::BITS;

    fn wire_shape(shape: &mut impl Shape) {
        shape.unit_variants("Ordering", &["Less", "Equal", "Greater"]);
    }

    fn survey_row(&self, survey: &mut Survey<'_>) {
        survey.bits(2);
    }

    fn encode_row<const COLUMNS: bool>(
        &self,
        writer: &mut Writer,
        pack: &mut Pack<'_>,
    ) -> Result<(), PakError> {
        pack.bits(writer, ordering_tag(*self), 2);
        Ok(())
    }

    fn decode_row<const COLUMNS: bool>(
        _: &mut Reader<'_>,
        unpack: &mut Unpack<'_>,
    ) -> Result<Self, PakError> {
        ordering(unpack.bits(2)? as usize)
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        writer.unsigned(ordering_tag(*self));
        Ok(())
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        ordering(reader.length()?)
    }
}

fn ordering_tag(value: Ordering) -> u64 {
    match value {
        Ordering::Less => 0,
        Ordering::Equal => 1,
        Ordering::Greater => 2,
    }
}

fn ordering(tag: usize) -> Result<Ordering, PakError> {
    match tag {
        0 => Ok(Ordering::Less),
        1 => Ok(Ordering::Equal),
        2 => Ok(Ordering::Greater),
        tag => Err(PakError::variant::<Ordering>(tag)),
    }
}
