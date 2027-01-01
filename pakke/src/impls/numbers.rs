use crate::{
    Encode, Failed, Fill, Guard, Kind, Most, Number, Pak, PakError, Reader, Shape, Sink, Slots,
    Source, Walk, Writer, slot,
    table::{
        BLOCK, What, byte_columns,
        plan::{Blocks, write_bits},
        read, write,
    },
};
use alloc::vec::Vec;
use bytemuck::allocation::try_cast_vec;
use core::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    num::NonZero,
};
#[cfg(feature = "uuid")]
use uuid::Uuid;

macro_rules! leaf {
    ($($args:tt)*) => {
        const STACK: usize = 0;

        #[cfg(feature = "zeroize")]
        fn wipe(&mut self, secret: bool) {
            #[allow(unused_imports)]
            use crate::Fallback as _;
            if secret {
                drop(Guard::new(self, |_, _| {}, true).protect());
            }
        }

        fn wire_shape(shape: &mut impl Shape) {
            shape.leaf(format_args!($($args)*));
        }
    };
}

macro_rules! number {
    (encode size $size:expr) => {
        const INLINE: usize = $size;
        const MOST: Most = Most::number(Self::KIND.longest());
        const SLOTS: Slots = Slots::number(Self::KIND);
        const CHUNK: usize = usize::MAX;
        const MIN_ROWS: usize = 128 / Self::KIND.units();

        const BULK: bool = true;

        fn copy(&self) -> Option<Self> {
            Some(*self)
        }

        fn empty() -> Option<Self> {
            Some(Self::ZERO)
        }

        fn columns(walk: &mut dyn Walk) {
            walk.number(Self::KIND);
        }

        fn items(walk: &mut dyn Walk) {
            walk.number(Self::LIST);
        }

        #[cfg_attr(fast, inline(always))]
        fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
            sink.number(*self);
            Ok(())
        }

        #[cfg_attr(fast, inline(always))]
        fn put_block<'v>(
            rows: impl Iterator<Item = &'v Self> + Clone,
            block: &mut write::Block<'_>,
        ) -> Result<(), PakError> {
            block.numbers(rows);
            Ok(())
        }

        #[inline]
        fn put_rows(
            values: &[Self],
            table: &mut write::Table,
            _: write::At<'_>,
        ) -> Result<(), PakError> {
            table.extend_numbers(values);
            Ok(())
        }

        fn put_list(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
            writer.number_rows(values.len(), values)
        }

        fn put_deque<S: Sink>(
            first: &[Self],
            second: &[Self],
            sink: &mut S,
        ) -> Result<(), PakError> {
            let mut values = [first, second].concat();
            let values = Guard::new(&mut values, Encode::wipe, sink.is_secret());
            sink.list(&values, const { slot::<Self>() })
        }

        encode_data!();
    };
    (decode) => {
        #[cfg_attr(fast, inline(always))]
        fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
            source.number()
        }

        #[inline]
        fn get_rows(
            table: &mut read::Table<'_>,
            count: usize,
            into: &mut impl Fill<Self>,
        ) -> Result<(), Failed> {
            table.read_numbers(count, into)
        }

        fn get_plain(
            reader: &mut Reader<'_>,
            count: usize,
            into: &mut impl Fill<Self>,
        ) -> Result<(), Failed> {
            let mut values = [Self::ZERO; BLOCK];
            let mut values = Guard::new(&mut values, Encode::wipe, reader.is_secret());
            let mut remaining = count;

            while remaining > 0 {
                let block = &mut values[..remaining.min(BLOCK)];
                Self::read_all(reader, block)?;

                for &value in block.iter() {
                    reader.check(into.add(value))?;
                }
                remaining -= block.len();
            }
            Ok(())
        }

        fn get_list(
            reader: &mut Reader<'_>,
            count: usize,
            packed: bool,
            _: fn(&mut Vec<Self>, bool),
        ) -> Result<Vec<Self>, Failed> {
            reader.number_rows(count, packed)
        }

        decode_data!();
    };
    (encode flat) => {
        const FLAT: bool = true;

        fn put_flat(rows: usize, values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
            writer.number_rows(rows, values)
        }
    };
    (decode flat) => {
        fn get_some<const N: usize>(table: &mut read::Table<'_>) -> Result<[Self; N], Failed> {
            table.number_array()
        }

        #[cfg_attr(fast, inline(always))]
        fn blank<const N: usize>() -> Option<[Self; N]> {
            Some([Self::ZERO; N])
        }

        fn get_raw<const N: usize, const M: usize>(
            reader: &mut Reader<'_>,
            count: usize,
            packed: bool,
        ) -> Option<Vec<[[Self; N]; M]>> {
            reader.raw_rows(count, packed)
        }

        fn fill_flat(
            values: &mut [Self],
            packed: bool,
            reader: &mut Reader<'_>,
        ) -> Result<(), Failed> {
            reader.fill_numbers(values, packed)
        }

        fn get_flat<const N: usize>(
            reader: &mut Reader<'_>,
            count: usize,
            packed: bool,
        ) -> Result<Vec<[Self; N]>, Failed> {
            reader.array_rows(count, packed)
        }
    };
    (encode arrays) => {
        #[cfg_attr(fast, inline(always))]
        fn put_array<S: Sink, const N: usize>(
            values: &[Self; N],
            sink: &mut S,
        ) -> Result<(), PakError> {
            sink.numbers(values)
        }
    };
    (decode arrays) => {
        #[cfg_attr(fast, inline(always))]
        fn get_array<'a, S: Source<'a>, const N: usize>(
            source: &mut S,
        ) -> Result<[Self; N], Failed> {
            let mut values = [Self::ZERO; N];
            let mut guard = Guard::new(&mut values, Encode::wipe, source.is_secret());
            source.numbers(&mut *guard)?;

            guard.disarm();
            Ok(values)
        }
    };
}

macro_rules! lane_slices {
    () => {
        #[inline]
        fn lanes(values: &[Self]) -> Option<&[Self::Lane]> {
            // On 32 bit targets, try_cast_slice can interpret two usize values as one u64.
            if size_of::<Self>() != size_of::<Self::Lane>() {
                return None;
            }
            bytemuck::try_cast_slice(values).ok()
        }
    };
    (mut) => {
        lane_slices!();

        #[inline]
        fn lanes_mut(values: &mut [Self]) -> Option<&mut [Self::Lane]> {
            bytemuck::try_cast_slice_mut(values).ok()
        }
    };
}

macro_rules! from_le_bytes {
    () => {
        fn of_bytes(bytes: &[u8]) -> Option<Vec<Self>> {
            let values = bytes.as_chunks::<{ size_of::<Self>() }>().0;
            copied(values, |bytes| Self::from_le_bytes(*bytes))
        }

        fn of_rows<const N: usize, const M: usize>(bytes: &[u8]) -> Option<Vec<[[Self; N]; M]>> {
            try_cast_vec(Self::of_bytes(bytes)?).ok()
        }
    };
}

// With inlining, the compiler no longer emits memcpy for misaligned slices.
#[inline(never)]
fn copied<F, T>(from: &[F], value: impl Fn(&F) -> T) -> Option<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(from.len()).ok()?;

    values.extend(from.iter().map(value));
    Some(values)
}

macro_rules! integers {
    ($($ty:ident as $lane:ident: $kind:ident),* $(,)?) => { $(
        impl Encode for $ty {
            type Bytes = Vec<u8>;

            leaf!("{}", stringify!($ty));
            number!(encode size size_of::<$lane>());
            number!(encode arrays);
        }
        impl Pak for $ty {
            number!(decode);
            number!(decode arrays);
        }
        impl Number for $ty {
            type Lane = $lane;

            const KIND: Kind = Kind::$kind(size_of::<$lane>() as u8);
            const ZERO: Self = 0;

            #[cfg_attr(fast, inline(always))]
            fn lane(self) -> $lane {
                self as $lane
            }

            #[cfg_attr(fast, inline(always))]
            fn of_lane(lane: $lane) -> Option<Self> {
                Some(lane as Self)
            }

            lane_slices!(mut);
            from_le_bytes!();

            #[cfg_attr(fast, inline(always))]
            fn write(self, writer: &mut Writer) {
                writer.$kind(self.into());
            }

            #[cfg_attr(fast, inline(always))]
            fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
                let value = reader.budget.check(reader.$kind())?;
                match Self::try_from(value) {
                    Ok(value) => Ok(value),
                    Err(_) => Err(reader.fail(out_of_range(value as u64))),
                }
            }
        }
    )* };
}
integers!(
    u16 as u16: unsigned,
    u32 as u32: unsigned,
    u64 as u64: unsigned,
    i16 as u16: signed,
    i32 as u32: signed,
    i64 as u64: signed,
);

macro_rules! word {
    ($($ty:ident as $wire:ident: $kind:ident),*) => { $(
        impl Encode for $ty {
            type Bytes = Vec<u8>;

            leaf!("{}", stringify!($ty));
            number!(encode size 8);
            number!(encode arrays);
        }
        impl Pak for $ty {
            number!(decode);
            number!(decode arrays);
        }
        impl Number for $ty {
            type Lane = u64;

            const KIND: Kind = Kind::$kind(8);
            const ZERO: Self = 0;

            #[cfg_attr(fast, inline(always))]
            fn lane(self) -> u64 {
                self as $wire as u64
            }

            #[cfg_attr(fast, inline(always))]
            fn of_lane(lane: u64) -> Option<Self> {
                Self::try_from(lane as $wire).ok()
            }

            lane_slices!();

            #[cfg_attr(fast, inline(always))]
            fn write(self, writer: &mut Writer) {
                writer.$kind(self as $wire);
            }

            #[cfg_attr(fast, inline(always))]
            fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
                let value = reader.budget.check(reader.$kind())? as u64;
                Self::of_lane(value).ok_or_else(|| reader.fail(out_of_range(value)))
            }
        }
    )* };
}
word!(usize as u64: unsigned, isize as i64: signed);

#[cold]
fn out_of_range(value: u64) -> PakError {
    PakError::invalid("number out of range", Some(value))
}

macro_rules! byte {
    ($kind:ident) => {
        type Lane = u8;

        const KIND: Kind = Kind::$kind(1);
        const LIST: Kind = Kind {
            max_packed_bits: 4,
            ..Self::KIND
        };
        const ZERO: Self = 0;

        #[cfg_attr(fast, inline(always))]
        fn lane(self) -> u8 {
            self as u8
        }

        #[cfg_attr(fast, inline(always))]
        fn of_lane(lane: u8) -> Option<Self> {
            Some(lane as Self)
        }

        lane_slices!(mut);

        #[cfg_attr(fast, inline(always))]
        fn write(self, writer: &mut Writer) {
            writer.byte(self as u8);
        }

        #[cfg_attr(fast, inline(always))]
        fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
            Ok(reader.budget.check(reader.byte())? as Self)
        }

        fn write_all(values: &[Self], writer: &mut Writer) {
            writer.fixed(bytemuck::cast_slice(values));
        }

        fn read_all(reader: &mut Reader<'_>, values: &mut [Self]) -> Result<(), Failed> {
            let bytes = reader.budget.check(reader.take(values.len()))?;
            values.copy_from_slice(bytemuck::cast_slice(bytes));
            Ok(())
        }

        fn of_bytes(bytes: &[u8]) -> Option<Vec<Self>> {
            copied(bytes, |&byte| byte as Self)
        }

        fn of_rows<const N: usize, const M: usize>(bytes: &[u8]) -> Option<Vec<[[Self; N]; M]>> {
            try_cast_vec(Self::of_bytes(bytes)?).ok()
        }
    };
}

impl Encode for u8 {
    type Bytes = Vec<u8>;

    leaf!("u8");
    number!(encode size 1);
    number!(encode flat);

    const BYTE: bool = true;

    #[cfg_attr(fast, inline(always))]
    fn put_array<S: Sink, const N: usize>(
        values: &[Self; N],
        sink: &mut S,
    ) -> Result<(), PakError> {
        sink.bytes(values)
    }
}
impl Pak for u8 {
    #[inline]
    fn get_shared<'a, S: Source<'a>, P: FromIterator<Self>>(
        source: &mut S,
    ) -> Result<Option<P>, Failed> {
        let bytes = source.raw_bytes()?;
        Ok(bytes.map(|bytes| bytes.iter().copied().collect()))
    }

    number!(decode);
    number!(decode flat);

    #[cfg_attr(fast, inline(always))]
    fn get_array<'a, S: Source<'a>, const N: usize>(source: &mut S) -> Result<[Self; N], Failed> {
        source.bytes()
    }
}
impl Number for u8 {
    byte!(unsigned);
}

impl Encode for i8 {
    type Bytes = Vec<u8>;

    leaf!("i8");
    number!(encode size 1);
    number!(encode arrays);
    number!(encode flat);
}
impl Pak for i8 {
    number!(decode);
    number!(decode arrays);
    number!(decode flat);
}
impl Number for i8 {
    byte!(signed);
}

macro_rules! floats {
    ($($ty:ident as $lane:ident),*) => { $(
        impl Encode for $ty {
            type Bytes = Vec<u8>;

            leaf!("{}", stringify!($ty));
            number!(encode size size_of::<$lane>());
            number!(encode arrays);
            number!(encode flat);
        }
        impl Pak for $ty {
            number!(decode);
            number!(decode arrays);
            number!(decode flat);
        }
        impl Number for $ty {
            type Lane = $lane;

            const KIND: Kind = Kind::float(size_of::<$lane>() as u8);
            const ZERO: Self = 0.0;

            #[cfg_attr(fast, inline(always))]
            fn lane(self) -> $lane {
                self.to_bits()
            }

            #[cfg_attr(fast, inline(always))]
            fn of_lane(lane: $lane) -> Option<Self> {
                Some(Self::from_bits(lane))
            }

            lane_slices!(mut);
            from_le_bytes!();

            #[cfg_attr(fast, inline(always))]
            fn write(self, writer: &mut Writer) {
                writer.fixed(&self.to_le_bytes());
            }

            #[cfg_attr(fast, inline(always))]
            fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
                let bytes = reader.budget.check(reader.array())?;
                Ok(Self::from_le_bytes(bytes))
            }

            #[inline]
            fn write_all(values: &[Self], writer: &mut Writer) {
                if cfg!(target_endian = "little") {
                    writer.fixed(bytemuck::cast_slice(values));
                } else {
                    values.iter().for_each(|value| value.write(writer));
                }
            }

            #[inline]
            fn read_all(reader: &mut Reader<'_>, values: &mut [Self]) -> Result<(), Failed> {
                let bytes = reader.budget.check(reader.take(size_of_val(values)))?;
                for (value, bytes) in values.iter_mut().zip(bytes.as_chunks().0) {
                    *value = Self::from_le_bytes(*bytes);
                }
                Ok(())
            }
        }
    )* };
}
floats!(f32 as u32, f64 as u64);

impl Encode for char {
    type Bytes = Vec<u8>;

    leaf!("char");
    number!(encode size 4);
    number!(encode arrays);
}
impl Pak for char {
    number!(decode);
    number!(decode arrays);
}
impl Number for char {
    type Lane = u32;

    const KIND: Kind = Kind {
        span: Self::MAX as u64,
        what: What::Char,
        ..Kind::unsigned(4)
    };
    const ZERO: Self = '\0';

    #[cfg_attr(fast, inline(always))]
    fn lane(self) -> u32 {
        self.into()
    }

    #[cfg_attr(fast, inline(always))]
    fn of_lane(lane: u32) -> Option<Self> {
        Self::from_u32(lane)
    }

    lane_slices!();

    #[cfg_attr(fast, inline(always))]
    fn write(self, writer: &mut Writer) {
        writer.unsigned(self.into());
    }

    #[cfg_attr(fast, inline(always))]
    fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
        let value = reader.budget.check(reader.unsigned())?;
        u32::try_from(value)
            .ok()
            .and_then(Self::from_u32)
            .ok_or_else(|| reader.fail(PakError::invalid("not a char", Some(value))))
    }
}

impl Encode for bool {
    type Bytes = Vec<u8>;

    leaf!("bool");
    number!(encode size 1);
    number!(encode arrays);

    const BITS: bool = true;
}
impl Pak for bool {
    number!(decode);
    number!(decode arrays);
}
impl Number for bool {
    type Lane = u8;

    const KIND: Kind = Kind {
        what: What::Bool,
        ..Kind::tag(2)
    };
    const LIST: Kind = Kind {
        what: What::Bits,
        ..Self::KIND
    };
    const ZERO: Self = false;

    #[cfg_attr(fast, inline(always))]
    fn lane(self) -> u8 {
        self.into()
    }

    #[cfg_attr(fast, inline(always))]
    fn of_lane(lane: u8) -> Option<Self> {
        Some(lane != 0)
    }

    lane_slices!();

    fn of_bits(bytes: &[u8]) -> Option<Vec<Self>> {
        let values = copied(bytes, |&byte| BOOLS.0[usize::from(byte)])?;
        Some(values.into_flattened())
    }

    #[cfg_attr(fast, inline(always))]
    fn write(self, writer: &mut Writer) {
        writer.byte(self.into());
    }

    #[cfg_attr(fast, inline(always))]
    fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
        match reader.budget.check(reader.byte())? {
            0 => Ok(false),
            1 => Ok(true),
            byte => Err(reader.fail(Self::refuse(byte))),
        }
    }

    fn write_all(values: &[Self], writer: &mut Writer) {
        if writer.count_only {
            writer.skipped += values.len().div_ceil(8);
            return;
        }

        let Some(lanes) = Self::lanes(values).filter(|_| values.len() >= BLOCK) else {
            for values in values.chunks(8) {
                let bits = values.iter().rev();
                let byte = bits.fold(0, |byte, &value| byte << 1 | u8::from(value));
                writer.bytes.push(byte);
            }
            return;
        };

        let (start, size) = (writer.bytes.len(), values.len().div_ceil(8));
        writer.bytes.resize(start + size + 16, 0);
        write_bits(&Blocks::list(lanes), 0, 1, &mut writer.bytes[start..]);
        writer.bytes.truncate(start + size);
    }

    fn read_all(reader: &mut Reader<'_>, values: &mut [Self]) -> Result<(), Failed> {
        let bytes = reader.budget.check(reader.take(values.len().div_ceil(8)))?;
        for (values, &byte) in values.chunks_mut(8).zip(bytes) {
            let mut bits = byte;
            for value in values {
                *value = bits & 1 == 1;
                bits >>= 1;
            }

            if bits != 0 {
                let error = PakError::invalid("unused bits aren't zero", Some(byte.into()));
                return Err(reader.fail(error));
            }
        }
        Ok(())
    }
}

// A lookup across a page boundary is several times slower.
#[repr(align(8))]
struct Bools([[bool; 8]; 256]);

static BOOLS: Bools = {
    let mut table = [[false; 8]; 256];
    let mut index = 0;
    while index < 256 * 8 {
        table[index / 8][index % 8] = (index / 8) >> (index % 8) & 1 == 1;
        index += 1;
    }
    Bools(table)
};

macro_rules! nonzero {
    ($($ty:ident),*) => { $(
        impl Encode for NonZero<$ty> {
            type Bytes = Vec<u8>;

            leaf!("NonZero<{}>", stringify!($ty));
            number!(encode size <$ty>::INLINE);
        }
        impl Pak for NonZero<$ty> {
            number!(decode);
        }
        impl Number for NonZero<$ty> {
            type Lane = <$ty as Number>::Lane;

            const KIND: Kind = <$ty>::KIND;
            const LIST: Kind = <$ty>::LIST;
            const ZERO: Self = Self::MIN;

            #[cfg_attr(fast, inline(always))]
            fn lane(self) -> Self::Lane {
                self.get().lane()
            }

            #[cfg_attr(fast, inline(always))]
            fn of_lane(lane: Self::Lane) -> Option<Self> {
                Self::new(<$ty>::of_lane(lane)?)
            }

            fn refuse(lane: Self::Lane) -> PakError {
                match <$ty>::of_lane(lane) {
                    Some(_) => invalid_zero(),
                    None => <$ty>::refuse(lane),
                }
            }

            #[cfg_attr(fast, inline(always))]
            fn write(self, writer: &mut Writer) {
                self.get().write(writer);
            }

            #[cfg_attr(fast, inline(always))]
            fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
                Self::new(<$ty>::read(reader)?).ok_or_else(|| reader.fail(invalid_zero()))
            }
        }
    )* };
}
nonzero!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);

#[cold]
fn invalid_zero() -> PakError {
    PakError::invalid("a NonZero can't be 0", Some(0))
}

macro_rules! wide {
    ($($ty:ident, |$value:ident| $unsigned:expr, |$bits:ident| $back:expr);*) => { $(
        impl Encode for $ty {
            type Bytes = Vec<u8>;

            leaf!("{}", stringify!($ty));

            const INLINE: usize = 16;
            const MOST: Most = Most::number(19);
            const SLOTS: Slots = u64::SLOTS.times(2);

            fn columns(walk: &mut dyn Walk) {
                walk.number(u64::KIND);
                walk.number(Kind {
                    what: What::HighHalf,
                    ..u64::KIND
                });
            }

            #[cfg_attr(fast, inline(always))]
            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                let $value = *self;
                sink.wide($unsigned);
                Ok(())
            }

            encode_data!();
        }
        impl Pak for $ty {
            #[cfg_attr(fast, inline(always))]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                let $bits = source.wide()?;
                Ok($back)
            }

            decode_data!();
        }
        impl Encode for NonZero<$ty> {
            type Bytes = Vec<u8>;

            leaf!("NonZero<{}>", stringify!($ty));

            const INLINE: usize = 16;
            const MOST: Most = <$ty>::MOST;
            const SLOTS: Slots = <$ty>::SLOTS;

            fn columns(walk: &mut dyn Walk) {
                <$ty>::columns(walk);
            }

            #[cfg_attr(fast, inline(always))]
            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                self.get().put_in(sink)
            }

            encode_data!();
        }
        impl Pak for NonZero<$ty> {
            #[cfg_attr(fast, inline(always))]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                Self::new(Pak::get_from(source)?).ok_or_else(|| source.fail(invalid_zero()))
            }

            decode_data!();
        }
    )* };
}
wide!(
    u128, |value| value, |bits| bits;
    i128,
        |value| (value << 1 ^ value >> 127) as u128,
        |bits| (bits >> 1) as i128 ^ -((bits & 1) as i128)
);

macro_rules! octets {
    ($ty:ty, $len:literal, |$value:ident| $octets:expr, $build:expr) => {
        impl Encode for $ty {
            type Bytes = Vec<u8>;

            leaf!("{}", stringify!($ty));

            const INLINE: usize = $len;
            const MOST: Most = u8::MOST.array($len);
            const SLOTS: Slots = Slots::bytes($len);

            fn columns(walk: &mut dyn Walk) {
                byte_columns($len, walk);
            }

            #[cfg_attr(fast, inline(always))]
            fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
                let $value = self;
                sink.bytes($octets)
            }

            encode_data!();
        }
        impl Pak for $ty {
            #[cfg_attr(fast, inline(always))]
            fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
                source.bytes::<$len>().map($build)
            }

            decode_data!();
        }
    };
}
octets!(Ipv4Addr, 4, |ip| &ip.octets(), Self::from);
octets!(Ipv6Addr, 16, |ip| &ip.octets(), Self::from);
#[cfg(feature = "uuid")]
octets!(Uuid, 16, |uuid| uuid.as_bytes(), Self::from_bytes);

impl Encode for IpAddr {
    type Bytes = Vec<u8>;

    leaf!("IpAddr");

    const INLINE: usize = size_of::<Self>();
    const MOST: Most = Most::variants([Ipv4Addr::MOST, Ipv6Addr::MOST]);
    const SLOTS: Slots = Slots::variants(2, 2);

    fn columns(walk: &mut dyn Walk) {
        walk.variants(
            2,
            &[
                (0, Ipv4Addr::SLOTS, Ipv4Addr::columns),
                (1, Ipv6Addr::SLOTS, Ipv6Addr::columns),
            ],
        );
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        if sink.is_counted(const { Self::MOST.bytes }) {
            return Ok(());
        }
        match self {
            Self::V4(ip) => sink.variant::<2, 2>(0, 0, ip),
            Self::V6(ip) => sink.variant::<2, 2>(1, 1, ip),
        }
    }

    encode_data!();
}
impl Pak for IpAddr {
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
