#[cfg(feature = "zeroize")]
pub use super::buffer::Buffer;
use super::{
    CALL_MEMORY, Encode, Entry, FREE_MEMORY, MEMORY_PER_BYTE, Number, PADDING, PakError, PakReason,
    Sink, Slots, Writer, deeper, levels, own_levels, slot,
    table::{
        self, Columns, TABLE_MEMORY,
        plan::{Blocks, write_numbers},
        write::Table,
    },
};
use alloc::{string::String, vec::Vec};
#[cfg(feature = "std")]
use core::cell::Cell;
use core::{any::type_name, mem};

#[cfg(not(feature = "zeroize"))]
pub type Buffer = Vec<u8>;

/// Turns a value into bytes. A slice gives the same bytes as a `Vec`, a `str` the same as a `String` and a reference the same as what it points at.
#[track_caller]
pub fn encode<T: Message + ?Sized>(value: &T) -> Result<Vec<u8>, (PakError, String)> {
    let (bytes, _) = encode_new(value, false)?;
    Ok(bytes)
}

/// The same as [`encode`], but it goes after what's in `bytes` already. When it fails they're like they were before.
///
/// With room for the message and 100 bytes more it doesn't allocate, only a long list of structs needs a few buffers for its columns. So clear the same `Vec` and use it again for something you send all the time.
#[track_caller]
pub fn encode_into<T: Message + ?Sized>(
    bytes: &mut Vec<u8>,
    value: &T,
) -> Result<(), (PakError, String)> {
    // One that's here already is probably big enough, so it only grows when it has to.
    let start = bytes.len();
    let buffer = match bytes.capacity() {
        0 => Vec::with_capacity(value.first_capacity()),
        _ => mem::take(bytes),
    };
    let mut lent = Lent {
        owner: bytes,
        writer: Writer::new(lent(buffer), start),
    };

    match encode_or_undo(value, &mut lent.writer) {
        Ok(()) => Ok(()),
        Err(error) => Err(error.reported("encode", type_name::<T>())),
    }
}

/// Also says if there's a secret in there.
#[inline]
#[track_caller]
pub fn encode_new<T: Message + ?Sized>(
    value: &T,
    trusted: bool,
) -> Result<(Vec<u8>, bool), (PakError, String)> {
    let mut writer = Writer::new(Buffer::with_capacity(value.first_capacity()), 0);
    writer.trusted = trusted;
    if let Err(error) = encode_or_undo(value, &mut writer) {
        return Err(error.reported("encode", type_name::<T>()));
    }

    #[cfg(feature = "zeroize")]
    let (secret, bytes) = (writer.bytes.is_secret(), writer.bytes.into_vec());
    #[cfg(not(feature = "zeroize"))]
    let (secret, bytes) = (false, writer.bytes);
    Ok((bytes, secret))
}

/// Like [`encode`] when somebody else sits between the value and the writer, for `explain`.
#[cfg(feature = "std")]
#[track_caller]
pub fn encode_through<T: Encode>(
    put: impl Fn(&mut Writer) -> Result<(), PakError>,
) -> Result<Vec<u8>, (PakError, String)> {
    let mut writer = Writer::new(Buffer::default(), 0);
    let levels = const { own_levels::<T>() };
    if let Err(error) = or_undo(&mut writer, |writer| encode_with(writer, levels, put)) {
        return Err(error.reported("encode", type_name::<T>()));
    }

    #[cfg(feature = "zeroize")]
    let bytes = writer.bytes.into_vec();
    #[cfg(not(feature = "zeroize"))]
    let bytes = writer.bytes;
    Ok(bytes)
}

/// What [`encode`] takes: something that is [`Encode`], a slice of them or a `str`.
#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}`",
    note = "put `#[derive(Pak)]` on it when it's your own type"
)]
pub trait Message: sealed::Sealed {
    #[doc(hidden)]
    fn first_capacity(&self) -> usize;

    #[doc(hidden)]
    fn encode_root(&self, writer: &mut Writer) -> Result<(), PakError>;
}
mod sealed {
    pub trait Sealed {}
}
impl<T: Encode> sealed::Sealed for T {}
impl<T: Encode> sealed::Sealed for [T] {}
impl sealed::Sealed for str {}

impl<T: Encode> Message for T {
    #[inline]
    fn first_capacity(&self) -> usize {
        self.initial_capacity()
    }

    #[inline]
    fn encode_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        encode_with(writer, const { own_levels::<T>() }, |writer| {
            self.put_in(writer)
        })
    }
}
impl<T: Encode> Message for [T] {
    fn first_capacity(&self) -> usize {
        Message::first_capacity(&self)
    }

    fn encode_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        Message::encode_root(&self, writer)
    }
}
impl Message for str {
    fn first_capacity(&self) -> usize {
        Message::first_capacity(&self)
    }

    fn encode_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        Message::encode_root(&self, writer)
    }
}

#[inline]
fn encode_or_undo<T: Message + ?Sized>(value: &T, writer: &mut Writer) -> Result<(), PakError> {
    or_undo(writer, |writer| value.encode_root(writer))
}

/// Everything is back like it was when this fails. A handwritten type can also catch a panic in here
/// and carry on.
#[inline]
fn or_undo(
    writer: &mut Writer,
    put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
) -> Result<(), PakError> {
    struct Undo<'a>(&'a mut Writer);
    impl Drop for Undo<'_> {
        fn drop(&mut self) {
            self.0.undo();
        }
    }

    let undo = Undo(writer);
    put(undo.0)?;
    mem::forget(undo);
    Ok(())
}

/// The bytes go back to whoever they belong to, also when somebody's code panics halfway.
struct Lent<'a> {
    owner: &'a mut Vec<u8>,
    writer: Writer,
}
impl Drop for Lent<'_> {
    #[inline]
    fn drop(&mut self) {
        let bytes = mem::take(&mut self.writer.bytes);
        #[cfg(feature = "zeroize")]
        let bytes = bytes.into_vec();
        *self.owner = bytes;
    }
}

#[inline]
fn encode_with(
    writer: &mut Writer,
    levels: usize,
    put: impl Fn(&mut Writer) -> Result<(), PakError>,
) -> Result<(), PakError> {
    match encode_lists(writer, levels, &put) {
        Err(error) if error.is_too_long() => {
            writer.undo();
            writer.plain = true;
            encode_lists(writer, levels, &put)
        }
        result => result,
    }
}

#[inline]
fn encode_lists(
    writer: &mut Writer,
    levels: usize,
    put: &impl Fn(&mut Writer) -> Result<(), PakError>,
) -> Result<(), PakError> {
    #[cfg(feature = "std")]
    let inside = OUTER.with(|outer| {
        let inside = outer.depth.get() != IDLE;
        // Somebody caught a panic in the last one, and that had a secret.
        #[cfg(feature = "zeroize")]
        if !inside {
            outer.found.set(false);
        }
        inside
    });
    #[cfg(not(feature = "std"))]
    let inside = false;
    if inside {
        go_inside(writer, levels)?;
    }
    #[cfg(feature = "zeroize")]
    if writer.secret {
        writer.mark_secret();
    }

    put(writer)?;
    if inside || writer.memory | writer.tables as u64 > FREE_MEMORY as u64 / 2 {
        writer.pay()?;
    }
    Ok(())
}

fn lent(bytes: Vec<u8>) -> Buffer {
    #[cfg(feature = "zeroize")]
    let bytes = Buffer::lent(bytes);
    bytes
}

/// The message whose handwritten type or conversion is running. When it's read, one that got
/// encoded in there uses up its depth and memory.
#[cfg(feature = "std")]
struct Outer {
    /// `IDLE` when there isn't one.
    depth: Cell<usize>,
    memory: Cell<u64>,
    secret: Cell<bool>,
    /// No `max_len`, this program is going to read it.
    trusted: Cell<bool>,
    /// One of the messages in there had a secret, so whoever has its bytes now has one too.
    #[cfg(feature = "zeroize")]
    found: Cell<bool>,
}
#[cfg(feature = "std")]
const IDLE: usize = usize::MAX;
#[cfg(feature = "std")]
std::thread_local! {
    static OUTER: Outer = const {
        Outer {
            depth: Cell::new(IDLE),
            memory: Cell::new(0),
            secret: Cell::new(false),
            trusted: Cell::new(false),
            #[cfg(feature = "zeroize")]
            found: Cell::new(false),
        }
    };
}

/// Every message in here goes out without `max_len`.
#[cfg(feature = "std")]
pub fn trusting<R>(run: impl FnOnce() -> R) -> R {
    OUTER.with(|outer| crate::same_program::trusting(&outer.trusted, run))
}

/// Only gets asked about something that's too long, so everybody else doesn't pay for it.
#[cold]
pub fn is_trusted() -> bool {
    #[cfg(feature = "std")]
    return OUTER.with(|outer| outer.trusted.get());
    #[cfg(not(feature = "std"))]
    false
}

#[cfg(feature = "std")]
#[cold]
fn go_inside(writer: &mut Writer, levels: usize) -> Result<(), PakError> {
    OUTER.with(|outer| {
        writer.trusted = outer.trusted.replace(writer.trusted);
        #[cfg(feature = "zeroize")]
        {
            writer.bytes.found = outer.found.replace(false);
        }

        writer.depth = deeper(outer.depth.get(), levels)?;
        writer.secret = outer.secret.get();
        Ok(())
    })
}
#[cfg(not(feature = "std"))]
fn go_inside(_: &mut Writer, _: usize) -> Result<(), PakError> {
    Ok(())
}

/// If the type that's writing right now got a secret from another message.
#[cfg(feature = "zeroize")]
#[cold]
pub fn has_found_secret() -> bool {
    #[cfg(feature = "std")]
    return OUTER.with(|outer| outer.found.get());
    #[cfg(not(feature = "std"))]
    false
}

/// The same for a message that's thrown away. It also puts back what was `found` before it, and
/// after the outermost one there's nobody left who has the secret.
#[cfg(feature = "zeroize")]
#[cold]
pub fn gives_up_secret(_found: bool) -> bool {
    #[cfg(feature = "std")]
    return OUTER.with(|outer| {
        let has = outer.found.get() || _found;
        outer.found.set(has && outer.depth.get() != IDLE);
        has
    });
    #[cfg(not(feature = "std"))]
    false
}

/// Runs somebody else's code from this depth, and says how much memory the messages in there need.
#[cfg(feature = "std")]
#[inline]
pub fn foreign<R>(depth: usize, secret: bool, run: impl FnOnce() -> R) -> (R, u64) {
    // Their code can panic, and this thread can still encode after that.
    struct Restore<'a> {
        outer: &'a Outer,
        depth: usize,
        memory: u64,
        secret: bool,
        trusted: bool,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.outer.depth.set(self.depth);
            self.outer.memory.set(self.memory);
            self.outer.secret.set(self.secret);
            self.outer.trusted.set(self.trusted);
        }
    }

    OUTER.with(|outer| {
        let restore = Restore {
            outer,
            depth: outer.depth.replace(depth),
            memory: outer.memory.replace(0),
            secret: outer.secret.get(),
            trusted: outer.trusted.get(),
        };
        outer.secret.set(secret || restore.secret);

        let result = run();
        (result, outer.memory.get())
    })
}
#[cfg(not(feature = "std"))]
#[inline]
pub fn foreign<R>(_: usize, _: bool, run: impl FnOnce() -> R) -> (R, u64) {
    (run(), 0)
}

/// How many bytes [`Writer::unsigned`] takes.
pub fn length_of(value: u64) -> usize {
    (64 - (value | 1).leading_zeros() as usize).div_ceil(7)
}

#[inline]
pub fn varint(bytes: &mut Buffer, value: u64) {
    if value < 0x80 {
        bytes.push(value as u8);
        return;
    }

    long_varint(bytes, value);
}

#[inline(never)]
fn long_varint(bytes: &mut Buffer, mut value: u64) {
    while value >= 1 << 28 {
        bytes.extend_from_slice(&[
            value as u8 | 0x80,
            (value >> 7) as u8 | 0x80,
            (value >> 14) as u8 | 0x80,
            (value >> 21) as u8 | 0x80,
        ]);
        value >>= 28;
    }

    let a = value as u8;
    let b = (value >> 7) as u8;
    let c = (value >> 14) as u8;
    let d = (value >> 21) as u8;

    match value {
        0..128 => bytes.push(a),
        128..16384 => bytes.extend_from_slice(&[a | 0x80, b]),
        16384..2097152 => bytes.extend_from_slice(&[a | 0x80, b | 0x80, c]),
        _ => bytes.extend_from_slice(&[a | 0x80, b | 0x80, c | 0x80, d]),
    }
}

impl Writer {
    fn new(bytes: Buffer, start: usize) -> Self {
        Self {
            bytes,
            start,
            memory: 0,
            tables: 0,
            depth: 0,
            secret: false,
            plain: false,
            trusted: false,
        }
    }

    /// For handwritten types in a table, their bytes go after each other.
    pub(super) fn inside(depth: usize) -> Self {
        Self {
            bytes: Buffer::default(),
            start: 0,
            memory: 0,
            tables: 0,
            depth,
            secret: false,
            plain: false,
            trusted: false,
        }
    }

    /// Back to what was there before this message.
    #[cold]
    #[inline(never)]
    fn undo(&mut self) {
        #[cfg(feature = "zeroize")]
        zeroize::Zeroize::zeroize(&mut self.bytes[self.start..]);
        self.bytes.truncate(self.start);
        self.memory = 0;
        self.tables = 0;
        self.leave_outer();
    }

    /// The one around it goes on like before, and it knows about our secret now.
    fn leave_outer(&mut self) {
        #[cfg(feature = "std")]
        OUTER.with(|outer| {
            if outer.depth.get() != IDLE {
                self.trusted = outer.trusted.replace(self.trusted);
                #[cfg(feature = "zeroize")]
                outer.found.set(self.bytes.found || self.bytes.is_secret());
            }
        });
    }

    // The reader only gives a message as much memory as its size allows, and a table can hold a lot more than that.
    #[cold]
    #[inline(never)]
    fn pay(&mut self) -> Result<(), PakError> {
        let memory = self.memory.saturating_add(self.tables as u64);
        let needed = memory.saturating_sub(FREE_MEMORY as u64);
        let needed = needed.div_ceil(MEMORY_PER_BYTE as u64);
        if memory == u64::MAX || needed > isize::MAX as u64 {
            return Err(PakReason::TooMuchMemory { max: usize::MAX }.into());
        }

        self.leave_outer();
        #[cfg(feature = "std")]
        OUTER.with(|outer| {
            // Nobody looks for a secret when there's no memory to add.
            #[cfg(feature = "zeroize")]
            let memory = memory.max(outer.found.get().into());
            outer.memory.set(outer.memory.get().saturating_add(memory));
        });

        let end = self.start.saturating_add(needed as usize);
        if end > self.bytes.len() {
            self.bytes.extend_from_slice(PADDING);
            self.bytes.resize(end.max(self.bytes.len()), 0);
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// How much of the message is written. In a list it can start over from 0, a long one keeps each field together.
    pub fn position(&self) -> usize {
        self.bytes.len() - self.start
    }

    #[cfg(feature = "zeroize")]
    pub(super) fn mark_secret(&mut self) {
        self.bytes.mark_secret();
    }

    #[inline]
    pub(super) fn custom<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(T::MEMORY.max(CALL_MEMORY));
        self.deeper::<T>(|writer| {
            let (depth, secret) = (writer.depth, writer.secret);
            let (result, memory) = foreign(depth, secret, || value.encode_data(writer));
            if memory > 0 {
                writer.had_messages(memory);
            }
            result
        })
    }

    /// Somebody else's code made messages of its own in here.
    #[cold]
    #[inline(never)]
    fn had_messages(&mut self, memory: u64) {
        self.memory = self.memory.saturating_add(memory);
        #[cfg(all(feature = "std", feature = "zeroize"))]
        self.keep_found();
    }

    /// The bytes with the secret are ours now.
    #[cfg(all(feature = "std", feature = "zeroize"))]
    fn keep_found(&mut self) {
        if OUTER.with(|outer| outer.found.replace(false)) {
            self.mark_secret();
        }
    }

    #[inline]
    fn deeper<T: Encode>(
        &mut self,
        put: impl FnOnce(&mut Self) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let outer = self.depth;
        self.depth = deeper(outer, const { levels::<T>() })?;
        let result = put(self);

        self.depth = outer;
        result
    }

    // A table would keep a copy of what's in it.
    pub(super) fn packs<T: Encode>(&self, count: usize) -> bool {
        count >= T::MIN_ROWS && !self.plain && !self.secret
    }

    #[inline]
    pub(super) fn count(&mut self, count: usize, packed: bool) -> Result<(), PakError> {
        match (count as u64).checked_mul(2) {
            Some(twice) => self.unsigned(twice + u64::from(packed)),
            None => return Err(PakError::too_long()),
        }
        Ok(())
    }

    pub(super) fn rows<T: Encode>(&mut self, values: &[T]) -> Result<(), PakError> {
        if self.packs::<T>(values.len()) {
            return self.table_rows(values);
        }

        self.count(values.len(), false)?;
        values.iter().try_for_each(|value| value.put_in(self))
    }

    fn table_rows<T: Encode>(&mut self, values: &[T]) -> Result<(), PakError> {
        let mut chunks = values.chunks(T::CHUNK);

        self.tables(
            T::items,
            T::ITEMS,
            T::CHUNK,
            values.len(),
            &mut |table, depth| {
                let values = chunks.next().unwrap_or_default();
                if const { T::SLOTS.only_numbers() && !T::FLAT } {
                    return table.extend_blocks(values, depth);
                }
                T::put_rows(values, table, depth)
            },
        )
    }

    /// One copy for all types, `put` fills in the next rows.
    fn tables(
        &mut self,
        columns: Columns,
        slots: Slots,
        chunk: usize,
        count: usize,
        put: &mut dyn FnMut(&mut Table, usize) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        self.count(count, true)?;
        let mut table = Table::with_rows(slots, count.min(chunk));
        #[cfg(feature = "zeroize")]
        {
            table.places = self.bytes.places.is_some();
        }

        for _ in 0..count.div_ceil(chunk) {
            put(&mut table, self.depth)?;
            let memory = table::write::finish(&mut table, columns, self)?;
            self.tables = self.tables.max(memory);
            #[cfg(all(feature = "std", feature = "zeroize"))]
            self.keep_found();
            table.clear();
        }
        Ok(())
    }

    /// The same for numbers, or for arrays of them as one long list.
    pub(super) fn number_rows<N: Number>(
        &mut self,
        rows: usize,
        values: &[N],
    ) -> Result<(), PakError> {
        let packed = self.packs::<N>(values.len());
        self.count(rows, packed)?;
        if !packed {
            N::write_all(values, self);
            return Ok(());
        }

        // An ArrayVec comes back through a table, with one more for every array around the numbers.
        self.tables = self.tables.max(16 * TABLE_MEMORY);

        if let Some(lanes) = N::lanes(values) {
            write_numbers(&Blocks::list(lanes), N::LIST, &mut self.bytes);
            return Ok(());
        }

        let mut table = Table::with_rows(N::SLOTS, values.len());
        table.extend_numbers(values);
        table::write::finish(&mut table, N::items, self)?;
        Ok(())
    }

    /// Writes a nested value, counting it against the depth and memory limits.
    #[inline]
    pub fn write<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(const { slot::<T>() });
        let outer = self.depth;
        self.depth = deeper(outer, const { own_levels::<T>().saturating_sub(1) })?;
        let result = value.put_in(self);

        self.depth = outer;
        result
    }

    /// Writes a length the way text does.
    #[inline]
    pub fn length(&mut self, length: usize) {
        self.unsigned(length as u64);
    }

    /// Writes LEB128, so anything under 128 is one byte.
    #[inline]
    pub fn unsigned(&mut self, value: u64) {
        varint(&mut self.bytes, value);
    }

    /// Writes zigzag LEB128, so small negative numbers stay small too.
    #[inline]
    pub fn signed(&mut self, value: i64) {
        self.unsigned(((value << 1) ^ (value >> 63)) as u64);
    }

    /// Writes a `u128` as LEB128.
    #[inline]
    pub fn unsigned_wide(&mut self, mut value: u128) {
        while value >= 0x80 {
            self.bytes.push(value as u8 | 0x80);
            value >>= 7;
        }

        self.bytes.push(value as u8);
    }

    /// Writes an `i128` as zigzag LEB128.
    #[inline]
    pub fn signed_wide(&mut self, value: i128) {
        self.unsigned_wide(((value << 1) ^ (value >> 127)) as u128);
    }

    /// Writes the length and then the bytes.
    #[inline]
    pub fn slice(&mut self, bytes: &[u8]) {
        self.length(bytes.len());
        self.bytes.extend_from_slice(bytes);
    }
}
impl Sink for Writer {
    type Outer = ();

    #[cfg_attr(fast, inline(always))]
    fn stream(&mut self) -> Result<&mut Writer, PakError> {
        Ok(self)
    }

    #[cfg_attr(fast, inline(always))]
    fn is_secret(&self) -> bool {
        self.secret
    }

    #[cfg_attr(fast, inline(always))]
    fn charge(&mut self, bytes: usize) {
        self.memory = self.memory.saturating_add(bytes as u64);
    }

    #[inline]
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        let (result, memory) = foreign(self.depth, self.secret, run);
        if memory > 0 {
            self.had_messages(memory);
        }
        result
    }

    #[cfg_attr(fast, inline(always))]
    fn number<N: Number>(&mut self, value: N) {
        value.write(self);
    }

    #[cfg_attr(fast, inline(always))]
    fn wide(&mut self, value: u128) {
        self.unsigned_wide(value);
    }

    #[cfg_attr(fast, inline(always))]
    fn tag<const VARIANTS: usize, const GROUPS: usize>(&mut self, tag: usize) {
        if const { VARIANTS <= 128 } {
            self.bytes.push(tag as u8);
        } else {
            self.length(tag);
        }
    }

    #[cfg_attr(fast, inline(always))]
    fn enter(&mut self, _: usize, _: Slots) -> Result<(), PakError> {
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn leave(&mut self, (): ()) {}

    #[inline]
    fn text(&mut self, text: &str) -> Result<(), PakError> {
        self.slice(text.as_bytes());
        Ok(())
    }

    #[inline]
    fn list<T: Encode>(&mut self, values: &[T], item: usize) -> Result<(), PakError> {
        if values.is_empty() {
            return self.count(0, false);
        }

        self.charge(item.saturating_mul(values.len()));
        self.deeper::<T>(|writer| T::put_list(values, writer))
    }

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        entries: impl Iterator<Item = E>,
        item: usize,
    ) -> Result<(), PakError> {
        if count == 0 {
            return self.count(0, false);
        }

        self.charge(item.saturating_mul(count));
        let mut entries = entries;
        self.deeper::<E::Row>(|writer| {
            if !writer.packs::<E::Row>(count) {
                writer.count(count, false)?;
                return entries.try_for_each(|entry| entry.put_entry(writer));
            }

            writer.tables(
                E::Row::items,
                E::Row::ITEMS,
                E::Row::CHUNK,
                count,
                &mut |table, depth| {
                    let mut rows = entries.by_ref().take(E::Row::CHUNK);
                    rows.try_for_each(|entry| entry.put_row(table, depth))
                },
            )
        })
    }

    #[inline]
    fn boxed<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(const { slot::<T>() });
        self.deeper::<T>(|writer| value.put_in(writer))
    }

    #[inline]
    fn array<T: Encode, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        values.iter().try_for_each(|value| value.put_in(self))
    }

    #[inline]
    fn numbers<T: Number, const N: usize>(&mut self, values: &[T; N]) -> Result<(), PakError> {
        T::write_all(values, self);
        Ok(())
    }

    #[cfg_attr(fast, inline(always))]
    fn bytes<const N: usize>(&mut self, bytes: &[u8; N]) -> Result<(), PakError> {
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }
}
