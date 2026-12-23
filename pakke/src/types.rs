use super::{
    Buffer, Defaults, Failed, Fill, Guard, PakError, Parts, Shape, Sink, Slots, Source, Walk,
    impls::{array, wrong_length},
    slot,
    table::{CHUNK, read, write},
};
use alloc::vec::Vec;
use arrayvec::ArrayVec;
#[cfg(feature = "zeroize")]
use core::ops::Range;
use core::{any::type_name, cell::Cell, mem::ManuallyDrop};

/// Something you can [`encode`](super::encode()), `#[derive(Pak)]` does it for you. It's its own trait because you can send something borrowed, but never read it back into a reference.
///
/// When writing an impl by hand, go through [`Writer::write`] for nested fields so the depth and memory limits still apply.
/// With `std`, [`pakke::encode`](super::encode()) calls in there count against the same depth and memory. With only `alloc` each call starts over, so limit how deep those go yourself.
#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}`",
    note = "put `#[derive(Pak)]` on it when it's your own type, or `#[pak(as = String)]` on the field when it's somebody else's",
    note = "one you write by hand needs two impls, `encode_data` goes in `impl Encode` and `decode_data` in `impl Pak`"
)]
pub trait Encode: Sized {
    /// Inline size counted when a collection or enum holds this type, assuming 8 byte pointers. One that borrows needs the number of the type that reads it, like `Money::INLINE` for a `MoneyRef`.
    const INLINE: usize = super::opaque_size::<Self>();

    /// Memory charged for every value of a handwritten type. You can set this to 0 if its bytes already cover it, then it counts for 32 because reading it takes time too.
    const MEMORY: usize = Self::INLINE;

    /// When you change a handwritten format or a type you encode in it, bump this so [`pakke::shape`](super::shape()) changes too.
    const VERSION: usize = 0;

    /// How much of this is on the stack while something inside it is read, 0 when nothing in it can nest.
    /// We can't see into a handwritten one, so it's never 0, not even without fields.
    #[doc(hidden)]
    const STACK: usize = Self::INLINE.saturating_add(1);

    #[doc(hidden)]
    const SLOTS: Slots = Slots::STREAM;

    /// The same for [`items`](Self::items).
    #[doc(hidden)]
    const ITEMS: Slots = Self::SLOTS;

    /// It has its own `encode_data`, so it counts its own depth and memory.
    #[doc(hidden)]
    const HANDWRITTEN: bool = true;

    /// It has `#[pak(secret)]` on the type.
    #[doc(hidden)]
    const SECRET: bool = false;

    /// There's a reference in it, so its own size has nothing to do with what gets read on the other end.
    #[doc(hidden)]
    const BORROWS: bool = false;

    /// The alignment on the other end, as far as it's over 16.
    #[doc(hidden)]
    const ALIGN: usize = align_of::<Self>();

    /// An array of these goes in words.
    #[doc(hidden)]
    const BYTE: bool = false;

    /// A list of arrays of these is as good as one long list.
    #[doc(hidden)]
    const FLAT: bool = false;

    /// A list of these goes out all at once, so with references to them somebody has to [`copy`](Self::copy) them first.
    #[doc(hidden)]
    const BULK: bool = Self::FLAT;

    /// How many rows of these a table has before the next one starts.
    #[doc(hidden)]
    const CHUNK: usize = CHUNK;

    /// A shorter list of these goes without a table, that takes a lot longer than the few bytes are worth.
    #[doc(hidden)]
    const MIN_ROWS: usize = 32;

    /// It borrows and nobody can read into it. Something with a skipped `&'static str` borrows too, that one can.
    #[doc(hidden)]
    const SENT_ONLY: bool = false;

    /// Which fields have a `#[pak(default)]`, with the variant they're in. For one on the enum it's `Defaults::WHOLE`.
    #[doc(hidden)]
    const DEFAULTS: &'static [(usize, usize)] = &[];

    /// It has a `#[pak(skip)]` that takes memory.
    #[doc(hidden)]
    const SKIPS: bool = false;

    /// The names from before, with the variant and the field like in [`DEFAULTS`](Self::DEFAULTS). It's `Defaults::WHOLE`
    /// for the type itself, and `Defaults::VARIANT` in the place of the field for a variant.
    #[doc(hidden)]
    const WAS: &'static [(usize, usize, &'static str)] = &[];

    /// What [`shape`](super::shape()) knows it by, a reference has to look like what it points at.
    #[doc(hidden)]
    fn name() -> &'static str {
        type_name::<Self>()
    }

    #[doc(hidden)]
    fn wire_shape(shape: &mut impl Shape) {
        shape.opaque::<Self>();
    }

    /// What's in it when the type is a secret.
    #[doc(hidden)]
    fn open_shape(shape: &mut impl Shape) {
        Self::wire_shape(shape);
    }

    #[doc(hidden)]
    fn columns(walk: &mut dyn Walk) {
        walk.stream();
    }

    /// The same, for a list with nothing else in it.
    #[doc(hidden)]
    fn items(walk: &mut dyn Walk) {
        Self::columns(walk);
    }

    /// Writes the fields with a default. For a type with parameters it's in [`Pak::defaults`], those can need a
    /// `T: Default`.
    #[doc(hidden)]
    fn own_defaults(_: &mut Defaults<'_>) -> Result<(), PakError> {
        Ok(())
    }

    #[doc(hidden)]
    fn initial_capacity(&self) -> usize {
        Self::INLINE.min(64)
    }

    /// Everything that isn't handwritten goes through these, for its own bytes and for its columns.
    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        sink.stream()?.custom(self)
    }

    /// Without the length around it when the type is a secret.
    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_open<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        self.put_in(sink)
    }

    /// This for up to 64 rows at once when `SLOTS` is only numbers, a struct does it one field at a time.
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

    /// A list of these in a table.
    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_rows(values: &[Self], table: &mut write::Table, depth: usize) -> Result<(), PakError> {
        table.extend(values, depth)
    }

    /// A list of these on its own.
    #[doc(hidden)]
    fn put_list(values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        writer.rows(values)
    }

    /// A list of arrays when they're `FLAT`.
    #[doc(hidden)]
    fn put_flat(_: usize, values: &[Self], writer: &mut Writer) -> Result<(), PakError> {
        writer.rows(values)
    }

    /// Both halves of a `VecDeque`, with the same bytes as a `Vec`.
    #[doc(hidden)]
    fn put_deque<S: Sink>(first: &[Self], second: &[Self], sink: &mut S) -> Result<(), PakError> {
        let count = first.len() + second.len();
        sink.entries(count, first.iter().chain(second), const { slot::<Self>() })
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn put_array<S: Sink, const N: usize>(
        values: &[Self; N],
        sink: &mut S,
    ) -> Result<(), PakError> {
        sink.array(values)
    }

    /// Only for the ones with `BULK`.
    #[doc(hidden)]
    fn copy(&self) -> Option<Self> {
        None
    }

    /// Something to put where a value was when it has to come out to get wiped, or where one would be if it wasn't refused.
    #[doc(hidden)]
    fn empty() -> Option<Self> {
        None
    }

    #[doc(hidden)]
    fn wipe(&mut self, _secret: bool) {}

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError>;
}

/// Use `#[derive(Pak)]` on the types you send. Something that borrows only gets [`Encode`] from it.
///
/// When writing an impl by hand, go through [`Reader::read`] for nested fields so the depth and memory limits still apply. [`pakke::decode`](super::decode()) calls in there count against the same ones, but only with `std`.
/// To reject a value in `decode_data`, return `Err(PakError::new("invalid tag"))`.
#[diagnostic::on_unimplemented(
    message = "pakke can't read `{Self}`",
    note = "something borrowed can only be sent, so read it into a type with `String` for `&str`, `Vec<T>` for `&[T]` and `T` for `&T`",
    note = "put `#[derive(Pak)]` on it when it's your own type, or `#[pak(as = String)]` on the field when it's somebody else's",
    note = "one you write by hand needs two impls, `encode_data` goes in `impl Encode` and `decode_data` in `impl Pak`"
)]
pub trait Pak: Encode {
    /// Goes through the types in it, in the order of [`wire_shape`](Encode::wire_shape).
    #[doc(hidden)]
    fn parts(_: &mut impl Parts) {}

    /// Writes the fields that an older file doesn't have.
    #[doc(hidden)]
    fn defaults(defaults: &mut Defaults<'_>) -> Result<(), PakError> {
        Self::own_defaults(defaults)
    }

    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        source.stream()?.custom()
    }

    /// Without the length around it when the type is a secret.
    #[doc(hidden)]
    #[cfg_attr(fast, inline(always))]
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        Self::get_from(source)
    }

    /// A struct gets built right where `with` puts it. Handing it back builds it on the stack, and
    /// copying the last few bytes of it from there waits for the small fields to get written.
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

    /// The items of a list that isn't in a table.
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

    /// The next `N` of a list in a table.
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

    /// A list of matrices, when nothing in it is packed.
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

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError>;
}

/// Where a handwritten [`Encode::encode_data`] writes its bytes.
pub struct Writer {
    pub(super) bytes: Buffer,
    /// What was in there before this message, see [`encode_into`](super::encode_into()).
    pub(super) start: usize,
    pub(super) memory: u64,
    /// The most that tables need at the same time, the reader is done with one before the next.
    pub(super) tables: usize,
    pub(super) depth: usize,
    pub(super) secret: bool,
    /// No tables, for a message with something too long for one.
    pub(super) plain: bool,
    /// No `max_len`. In a message inside another one this is what the outer one gets back.
    pub(super) trusted: bool,
}

/// What the message can still use. A decode call in a handwritten type carries on with it.
pub struct Budget {
    /// More than 32 bits, or a message of 512 MiB couldn't even start on wasm.
    pub left: Cell<u64>,
    pub limit: Cell<u64>,
    pub depth: Cell<usize>,
    /// Whether that handwritten type is in a secret.
    pub secret: Cell<bool>,
    /// No `max_len`, the message comes from this program.
    pub trusted: Cell<bool>,
    /// The same for the next message that starts inside this one.
    pub trust_next: Cell<bool>,
    /// The bytes come out of `decode_from`.
    pub converted: Cell<bool>,
    /// Somebody wants to know where the secrets are.
    #[cfg(feature = "zeroize")]
    pub watched: Cell<bool>,
    /// Those, as addresses.
    #[cfg(feature = "zeroize")]
    pub secrets: ManuallyDrop<Cell<Vec<Range<usize>>>>,
    /// What went wrong, for a [`Failed`]. A thread local with something to drop is slower to get to.
    pub error: ManuallyDrop<Cell<Option<PakError>>>,
}

/// Where a handwritten [`Pak::decode_data`] reads its bytes from.
pub struct Reader<'a> {
    pub(super) rest: &'a [u8],
    pub(super) total: usize,
    pub(super) budget: &'a Budget,
    pub(super) depth: usize,
    pub(super) secret: bool,
}
