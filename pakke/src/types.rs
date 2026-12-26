use super::{
    Buffer, Defaults, Failed, Fill, Guard, Most, PakError, Parts, SentBytes, Shape, Sink, Slots,
    Source, Walk,
    impls::{array, wrong_length},
    slot,
    table::{CHUNK, read, write},
};
use alloc::vec::Vec;
use arrayvec::ArrayVec;
#[cfg(feature = "zeroize")]
use core::ops::Range;
use core::{any::type_name, cell::Cell, mem::ManuallyDrop};

/// The part of `#[derive(Pak)]` that lets you [send](super::encode()) a value. A struct that borrows its fields only
/// gets this part, see [`trait@Pak`].
///
/// To pick your own bytes, implement [`encode_data`](Self::encode_data) and
/// [`Pak::decode_data`] yourself.
#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}`",
    note = "put `#[derive(Pak)]` on it when it's your own type, or `#[pak(as = String)]` on the field when it's somebody else's",
    note = "one you write by hand needs two impls, `encode_data` goes in `impl Encode` and `decode_data` in `impl Pak`",
    note = "a type from `zeroize`, `uuid`, `jiff` or `arrayvec` needs the feature of pakke with that name",
    note = "when it's a type parameter, put `#[pak(bound = \"A: Pak, B: Pak\")]` with all of them on the type"
)]
pub trait Encode: Sized {
    /// A `Vec<u8>`, or a `PakSecretBytes` when there's something in it that has to be wiped.
    ///
    /// Pakke can't see what your [`encode_data`](Self::encode_data) writes. When that's a secret and this is a
    /// `Vec<u8>`, `encode` fails with [`UnsaidSecret`](super::PakReason::UnsaidSecret).
    type Bytes: SentBytes;

    /// How much room to count for this type in a collection or enum, assuming 8 byte
    /// pointers. For a borrowed type use the size on the receiving end, e.g.
    /// `Money::INLINE` for `MoneyRef`.
    const INLINE: usize = super::opaque_size::<Self>();

    /// Memory to count per value when you implement `Encode` yourself. Set it to 0 when the bytes already cover it,
    /// pakke still counts 32 bytes per call.
    const MEMORY: usize = Self::INLINE;

    /// Bump this when you change what [`encode_data`](Self::encode_data) writes, also when a type inside it changes.
    /// [`shape`](super::shape()) can't see inside your function.
    const VERSION: usize = 0;

    #[doc(hidden)]
    const STACK: usize = Self::INLINE.saturating_add(1);

    #[doc(hidden)]
    const SLOTS: Slots = Slots::STREAM;

    #[doc(hidden)]
    const ITEMS: Slots = Self::SLOTS;

    #[doc(hidden)]
    const MAX_BYTES: usize = usize::MAX;

    #[doc(hidden)]
    const MAX_ITEMS: usize = usize::MAX;

    #[doc(hidden)]
    const MOST: Most = Most::UNLIMITED;

    #[doc(hidden)]
    const HANDWRITTEN: bool = true;

    #[doc(hidden)]
    const SECRET: bool = false;

    #[doc(hidden)]
    const SHOWS: bool = !Self::SECRET && <Self::Bytes as SentBytes>::SECRET;

    #[doc(hidden)]
    const BORROWS: bool = false;

    #[doc(hidden)]
    const ALIGN: usize = align_of::<Self>();

    #[doc(hidden)]
    const BYTE: bool = false;

    #[doc(hidden)]
    const FLAT: bool = false;

    #[doc(hidden)]
    const BULK: bool = Self::FLAT;

    #[doc(hidden)]
    const CHUNK: usize = CHUNK;

    #[doc(hidden)]
    const MIN_ROWS: usize = 32;

    #[doc(hidden)]
    const SENT_ONLY: bool = false;

    /// The variant and the field. For a `#[pak(default)]` on the enum it's `Defaults::WHOLE`.
    #[doc(hidden)]
    const DEFAULTS: &'static [(usize, usize)] = &[];

    #[doc(hidden)]
    const RESETS: &'static [(usize, usize)] = &[];

    #[doc(hidden)]
    const SKIPS: bool = false;

    /// The variant, the field and the old name. It's `Defaults::WHOLE` for the type itself, and `Defaults::VARIANT` in
    /// the place of the field for a variant.
    #[doc(hidden)]
    const WAS: &'static [(usize, usize, &'static str)] = &[];

    /// The shape goes by this, so a reference has to give the name of what it points at.
    #[doc(hidden)]
    fn name() -> &'static str {
        type_name::<Self>()
    }

    #[doc(hidden)]
    fn wire_shape(shape: &mut impl Shape) {
        shape.opaque::<Self>();
    }

    #[doc(hidden)]
    fn open_shape(shape: &mut impl Shape) {
        Self::wire_shape(shape);
    }

    #[doc(hidden)]
    fn columns(walk: &mut dyn Walk) {
        walk.stream();
    }

    #[doc(hidden)]
    fn items(walk: &mut dyn Walk) {
        Self::columns(walk);
    }

    #[doc(hidden)]
    fn own_defaults(_: &mut Defaults<'_>) -> Result<(), PakError> {
        Ok(())
    }

    #[doc(hidden)]
    fn initial_capacity(&self) -> usize {
        let fields = Self::SLOTS.units.saturating_mul(2);
        Self::INLINE.min(fields.clamp(64, 1024)) + 1
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        sink.sized(|writer| writer.custom(self))
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_open<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        self.put_in(sink)
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_block<'v>(
        rows: impl Iterator<Item = &'v Self> + Clone,
        block: &mut write::Block<'_>,
    ) -> Result<(), PakError>
    where
        Self: 'v,
    {
        block.each(Self::SLOTS, rows, |value, sink| value.put_in(sink))
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_rows(values: &[Self], table: &mut write::Table, depth: usize) -> Result<(), PakError> {
        table.extend(values, depth)
    }

    #[doc(hidden)]
    fn put_list(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        writer.rows(values)
    }

    #[doc(hidden)]
    fn put_flat(_: usize, values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        writer.rows(values)
    }

    #[doc(hidden)]
    fn put_deque<S: Sink>(first: &[Self], second: &[Self], sink: &mut S) -> Result<(), PakError> {
        let values: Vec<_> = first.iter().chain(second).collect();
        sink.list(&values, const { slot::<Self>() })
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_array<S: Sink, const N: usize>(
        values: &[Self; N],
        sink: &mut S,
    ) -> Result<(), PakError> {
        sink.array(values)
    }

    #[doc(hidden)]
    fn copy(&self) -> Option<Self> {
        None
    }

    #[doc(hidden)]
    fn empty() -> Option<Self> {
        None
    }

    #[doc(hidden)]
    fn wipe(&mut self, _secret: bool) {}

    /// Use [`Writer::write`] for each value so they all count towards the same depth
    /// and memory limits. Nested calls to [`encode`](super::encode()) only share
    /// those with `std`. Without it each call starts over, so limit how deep those go yourself.
    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError>;
}

/// Derive `Pak` on a struct or enum to [encode](super::encode()) and [decode](super::decode()) it.
///
/// A struct with borrowed fields can only be sent. To read it, derive `Pak` on another struct with `String` for `&str`,
/// `Vec<T>` for `&[T]` and `T` for `&T`.
#[diagnostic::on_unimplemented(
    message = "pakke can't read `{Self}`",
    note = "something borrowed can only be sent, so read it into a type with `String` for `&str`, `Vec<T>` for `&[T]` and `T` for `&T`",
    note = "put `#[derive(Pak)]` on it when it's your own type, or `#[pak(as = String)]` on the field when it's somebody else's",
    note = "one you write by hand needs two impls, `encode_data` goes in `impl Encode` and `decode_data` in `impl Pak`",
    note = "a type from `zeroize`, `uuid`, `jiff` or `arrayvec` needs the feature of pakke with that name"
)]
pub trait Pak: Encode {
    #[doc(hidden)]
    fn parts(_: &mut impl Parts) {}

    #[doc(hidden)]
    fn defaults(defaults: &mut Defaults<'_>) -> Result<(), PakError> {
        Self::own_defaults(defaults)
    }

    #[doc(hidden)]
    fn try_field(_: (usize, usize), _: &mut Reader<'_>) -> Result<(), Failed> {
        Ok(())
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        source.sized()?.custom()
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        Self::get_from(source)
    }

    /// Returning a struct builds it on the stack and copies it from there, `with` puts it right where it goes.
    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_with<'a, S: Source<'a>, R>(
        source: &mut S,
        with: impl FnOnce(Self) -> R,
    ) -> Result<R, Failed> {
        Self::get_from(source).map(with)
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_rows(
        table: &mut read::Table<'_>,
        count: usize,
        into: &mut impl Fill<Self>,
    ) -> Result<(), Failed> {
        table.read(count, into)
    }

    #[doc(hidden)]
    fn get_list(
        reader: &mut Reader<'_>,
        count: usize,
        packed: bool,
        wipe: fn(&mut Vec<Self>, bool),
    ) -> Result<Vec<Self>, Failed> {
        let mut values = Vec::new();
        let mut guard = Guard::new(&mut values, wipe, reader.is_secret());
        reader.rows(count, packed, &mut *guard)?;

        guard.disarm();
        Ok(values)
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_plain(
        reader: &mut Reader<'_>,
        count: usize,
        into: &mut impl Fill<Self>,
    ) -> Result<(), Failed> {
        for _ in 0..count {
            let added = Self::get_with(reader, |value| into.add(value))?;
            reader.check(added)?;
        }
        Ok(())
    }

    #[doc(hidden)]
    fn get_some<const N: usize>(table: &mut read::Table<'_>) -> Result<[Self; N], Failed> {
        array(table.budget, table.budget.in_secret(), || {
            let mut one = ArrayVec::<_, 1>::new();
            Self::get_rows(table, 1, &mut one)?;
            one.pop().ok_or_else(|| table.budget.fail(wrong_length()))
        })
    }

    #[doc(hidden)]
    fn blank<const N: usize>() -> Option<[Self; N]> {
        None
    }

    #[doc(hidden)]
    fn get_raw<const N: usize, const M: usize>(
        _: &mut Reader<'_>,
        _: usize,
        _: bool,
    ) -> Option<Vec<[[Self; N]; M]>> {
        None
    }

    #[doc(hidden)]
    fn fill_flat(_: &mut [Self], _: bool, reader: &mut Reader<'_>) -> Result<(), Failed> {
        reader.check(Err(wrong_length()))
    }

    #[doc(hidden)]
    fn get_flat<const N: usize>(
        reader: &mut Reader<'_>,
        count: usize,
        packed: bool,
    ) -> Result<Vec<[Self; N]>, Failed> {
        let mut values = Vec::new();
        let mut guard = Guard::new(&mut values, Encode::wipe, reader.is_secret());
        reader.rows(count, packed, &mut *guard)?;

        guard.disarm();
        Ok(values)
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_array<'a, S: Source<'a>, const N: usize>(source: &mut S) -> Result<[Self; N], Failed> {
        source.array()
    }

    #[cfg(feature = "zeroize")]
    #[doc(hidden)]
    fn get_secret(reader: &mut Reader<'_>) -> Result<Self, Failed>
    where
        Self: super::Wipe,
    {
        Self::get_open(reader)
    }

    /// Use [`Reader::read`] in the order you wrote the values with [`Writer::write`], and read all of them.
    /// Return `Err(PakError::new("invalid tag"))` to reject a value.
    ///
    /// Nested calls to [`decode`](super::decode()) only share the depth and memory limits with `std`.
    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError>;
}

/// Write the parts of your value here in [`Encode::encode_data`].
pub struct Writer {
    pub(super) bytes: Buffer,
    pub(super) start: usize,
    /// Where the length of the handwritten type we're in goes. Until it's done, the byte there says how many we left.
    pub(super) open: usize,
    pub(super) memory: u64,
    pub(super) items: u64,
    pub(super) tables: usize,
    pub(super) depth: usize,
    pub(super) secret: bool,
    pub(super) plain: bool,
    /// In a nested message this holds the outer writer's trust setting until we return.
    #[cfg_attr(not(feature = "std"), allow(dead_code))]
    pub(super) trusted: bool,
    pub(super) skips: bool,
    pub(super) skipped: usize,
    pub(super) measures: bool,
}

pub struct Budget {
    /// More than 32 bits, or a message of 512 MiB couldn't even start on wasm.
    pub left: Cell<u64>,
    pub limit: Cell<u64>,
    pub depth: Cell<usize>,
    pub items: Cell<u64>,
    pub max_items: Cell<u64>,
    pub secret: Cell<bool>,
    pub trusted: Cell<bool>,
    pub trust_next: Cell<bool>,
    #[cfg(feature = "zeroize")]
    pub watched: Cell<bool>,
    #[cfg(feature = "zeroize")]
    pub secrets: ManuallyDrop<Cell<Vec<Range<usize>>>>,
    /// Not dropped, because a thread local with something to drop is slower to get to.
    pub error: ManuallyDrop<Cell<Option<PakError>>>,
}

/// Read the parts of your value here in [`Pak::decode_data`].
pub struct Reader<'a> {
    pub(super) rest: &'a [u8],
    pub(super) total: usize,
    pub(super) budget: &'a Budget,
    pub(super) depth: usize,
    pub(super) secret: bool,
}
