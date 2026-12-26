#[cfg(feature = "zeroize")]
pub use super::buffer::Buffer;
use super::{
    CALL_MEMORY, Encode, Entry, FREE_MEMORY, ITEMS, MEMORY_PER_BYTE, Number, PADDING, PakError,
    PakReason, SentBytes, Sink, Slots, WHOLE, Writer, allowed, deeper, levels, own_levels, slot,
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

/// Encodes one message. Use [`encode_into`](crate::encode_into()) if you already have a buffer.
///
/// With a `#[pak(secret)]` in the type you get a `PakSecretBytes`. It reads as a `&[u8]` just like a `Vec` does and
/// wipes itself when you drop it.
///
/// You can send a reference anywhere you'd send the value, like `"Katten"` for a `String` and `&players[10..20]` for a
/// `Vec<Player>`. An array has no length in front, so for a `Vec<u8>` send `&numbers[..]`.
#[inline]
#[track_caller]
pub fn encode<T: Message + ?Sized>(value: &T) -> Result<T::Sent, (PakError, String)> {
    match encode_sent(value) {
        Ok(bytes) => Ok(bytes),
        Err(error) => Err(error.reported("encode", type_name::<T>())),
    }
}

#[inline]
pub fn encode_sent<T: Message + ?Sized>(value: &T) -> Result<T::Sent, PakError> {
    let mut writer = Writer::new(Buffer::with_capacity(value.first_capacity()), 0);
    encode_or_undo(value, &mut writer)?;

    #[cfg(feature = "zeroize")]
    let (has_secret, bytes) = (writer.has_own_secret(), writer.bytes.into_vec());
    #[cfg(not(feature = "zeroize"))]
    let (has_secret, bytes) = (false, writer.bytes);
    if !T::Sent::SECRET && has_secret {
        return Err(unsaid(bytes));
    }
    Ok(T::Sent::from_vec(bytes))
}

#[cold]
fn unsaid(_bytes: Vec<u8>) -> PakError {
    #[cfg(feature = "zeroize")]
    drop(crate::PakSecretBytes::from(_bytes));

    let msg = "something in here writes a secret and its type says that the bytes are a plain `Vec<u8>`. Put `type Bytes = PakSecretBytes` in the handwritten `impl Encode`";
    PakReason::UnsaidSecret { msg }.into()
}

/// Appends a message to `bytes`. On error you keep what you had before the call.
///
/// Call `bytes.clear()` between messages to reuse the allocation. With a secret in the type `bytes` is a
/// `PakSecretBytes`.
///
/// Packing can take a little more room than ends up in the message, so leave about 100 bytes of spare capacity when the
/// buffer shouldn't grow. Long lists of structs also need temporary buffers.
#[track_caller]
pub fn encode_into<T: Message + ?Sized>(
    bytes: &mut T::Sent,
    value: &T,
) -> Result<(), (PakError, String)> {
    let bytes = bytes.as_vec();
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
        #[cfg(feature = "zeroize")]
        Ok(()) if !T::Sent::SECRET && lent.writer.has_own_secret() => {
            lent.writer.undo();
            Err(unsaid(Vec::new()).reported("encode", type_name::<T>()))
        }
        Ok(()) => Ok(()),
        Err(error) => Err(error.reported("encode", type_name::<T>())),
    }
}

/// How long the message is, to see if it fits before you send it. Checks the same limits as [`encode`].
#[track_caller]
pub fn encoded_len<T: Message + ?Sized>(value: &T) -> Result<usize, (PakError, String)> {
    let measured = apart(|| {
        let mut writer = Writer::new(Buffer::default(), 0);
        writer.skips = true;
        encode_or_undo(value, &mut writer)?;
        #[cfg(feature = "zeroize")]
        if !T::Sent::SECRET && writer.has_own_secret() {
            return Err(unsaid(Vec::new()));
        }
        Ok(writer.position())
    });
    match measured {
        Ok(length) => Ok(length),
        Err(error) => {
            let error: PakError = error;
            Err(error.reported("encoded_len", type_name::<T>()))
        }
    }
}

/// The bool says if there's a secret, and a message written inside a secret counts too.
#[cfg(feature = "std")]
#[track_caller]
pub fn encode_trusted<T: Message + ?Sized>(
    value: &T,
) -> Result<(Vec<u8>, bool), (PakError, String)> {
    let mut writer = Writer::new(Buffer::with_capacity(value.first_capacity()), 0);
    writer.trusted = true;
    if let Err(error) = encode_or_undo(value, &mut writer) {
        return Err(error.reported("encode", type_name::<T>()));
    }

    #[cfg(feature = "zeroize")]
    let (secret, bytes) = (writer.bytes.is_secret(), writer.bytes.into_vec());
    #[cfg(not(feature = "zeroize"))]
    let (secret, bytes) = (false, writer.bytes);
    Ok((bytes, secret))
}

#[cfg(feature = "std")]
#[track_caller]
pub fn encode_through<T: Encode>(
    put: impl Fn(&mut Writer) -> Result<(), PakError>,
) -> Result<Vec<u8>, (PakError, String)> {
    let mut writer = Writer::new(Buffer::default(), 0);
    if let Err(error) = or_undo(&mut writer, |writer| encode_limited::<T>(writer, put)) {
        return Err(error.reported("encode", type_name::<T>()));
    }

    #[cfg(feature = "zeroize")]
    let bytes = writer.bytes.into_vec();
    #[cfg(not(feature = "zeroize"))]
    let bytes = writer.bytes;
    Ok(bytes)
}

/// What [`encode`] takes. You get this for any [`Encode`], a slice of them or a `str`.
#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}`",
    note = "put `#[derive(Pak)]` on it when it's your own type"
)]
pub trait Message: sealed::Sealed {
    /// The [`Bytes`](Encode::Bytes) of the type.
    type Sent: SentBytes;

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
    type Sent = T::Bytes;

    #[inline]
    fn first_capacity(&self) -> usize {
        self.initial_capacity()
    }

    #[inline]
    fn encode_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        encode_limited::<T>(writer, |writer| self.put_in(writer))
    }
}
impl<T: Encode> Message for [T] {
    type Sent = T::Bytes;

    fn first_capacity(&self) -> usize {
        Message::first_capacity(&self)
    }

    fn encode_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        Message::encode_root(&self, writer)
    }
}
impl Message for str {
    type Sent = Vec<u8>;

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
fn encode_limited<T: Encode>(
    writer: &mut Writer,
    put: impl Fn(&mut Writer) -> Result<(), PakError>,
) -> Result<(), PakError> {
    encode_with(writer, const { own_levels::<T>() }, put)?;

    if const { T::MAX_BYTES < usize::MAX || T::MAX_ITEMS < usize::MAX } {
        let items = usize::try_from(writer.items).unwrap_or(usize::MAX);
        allowed(writer.position(), T::MAX_BYTES, WHOLE)?;
        allowed(items, T::MAX_ITEMS, ITEMS)?;
    }
    Ok(())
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

#[cfg(feature = "std")]
struct Outer {
    depth: Cell<usize>,
    memory: Cell<u64>,
    secret: Cell<bool>,
    trusted: Cell<bool>,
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

#[cfg(feature = "std")]
pub fn trusting<R>(run: impl FnOnce() -> R) -> R {
    OUTER.with(|outer| crate::same_program::trusting(&outer.trusted, run))
}

fn apart<R>(run: impl FnOnce() -> R) -> R {
    #[cfg(feature = "std")]
    let before = OUTER.with(|outer| outer.memory.get());
    let result = run();
    #[cfg(feature = "std")]
    OUTER.with(|outer| outer.memory.set(before));
    result
}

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

#[cfg(feature = "zeroize")]
#[cold]
pub fn has_found_secret() -> bool {
    #[cfg(feature = "std")]
    return OUTER.with(|outer| outer.found.get());
    #[cfg(not(feature = "std"))]
    false
}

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

#[cfg(feature = "std")]
#[inline]
pub fn foreign<R>(depth: usize, secret: bool, run: impl FnOnce() -> R) -> (R, u64) {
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

const NOT_OPEN: usize = usize::MAX;

const BIG_ITEM: usize = 1024;
const MOST_AHEAD: usize = 16 << 20;

pub const fn length_of(value: u64) -> usize {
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
    #[inline]
    fn new(bytes: Buffer, start: usize) -> Self {
        Self {
            bytes,
            start,
            open: NOT_OPEN,
            memory: 0,
            items: 0,
            tables: 0,
            depth: 0,
            secret: false,
            plain: false,
            trusted: false,
            skips: false,
            skipped: 0,
            measures: false,
        }
    }

    pub(super) fn inside(depth: usize) -> Self {
        Self {
            depth,
            ..Self::new(Buffer::default(), 0)
        }
    }

    #[cold]
    #[inline(never)]
    fn undo(&mut self) {
        #[cfg(feature = "zeroize")]
        super::buffer::wipe(&mut self.bytes[self.start..]);
        self.bytes.truncate(self.start);
        self.skipped = 0;
        self.memory = 0;
        self.items = 0;
        self.tables = 0;
        self.leave_outer();
    }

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

    // The reader only gives a message as much memory as its size allows, so one that needs more gets longer.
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
            // With 0 here nobody calls `had_messages`, and that's what finds the secret.
            #[cfg(feature = "zeroize")]
            let memory = memory.max(outer.found.get().into());
            outer.memory.set(outer.memory.get().saturating_add(memory));
        });

        let end = self.start.saturating_add(needed as usize);
        let length = self.bytes.len() + self.skipped;
        if end > length && self.skips {
            self.skipped += PADDING.len().max(end - length);
        } else if end > length {
            self.bytes.extend_from_slice(PADDING);
            self.bytes.resize(end.max(self.bytes.len()), 0);
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// How much of the message is written. In a long list it can start over from 0, each field is kept together there.
    /// What a handwritten type wrote can still move a bit when its length goes in front.
    pub fn position(&self) -> usize {
        self.bytes.len() - self.start + self.skipped
    }

    #[cfg(feature = "zeroize")]
    #[inline]
    fn has_own_secret(&self) -> bool {
        self.bytes.is_secret() && !self.secret
    }

    #[cfg(feature = "zeroize")]
    pub(super) fn mark_secret(&mut self) {
        self.bytes.mark_secret();
    }

    #[inline]
    pub(super) fn custom<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(T::MEMORY.max(CALL_MEMORY));
        // It can write a password like any other text, and only its `Bytes` say so.
        #[cfg(feature = "zeroize")]
        if const { <T::Bytes as SentBytes>::SECRET } {
            self.mark_secret();
        }
        self.deeper::<T>(|writer| {
            let (depth, secret) = (writer.depth, writer.secret);
            let (result, memory) = foreign(depth, secret, || value.encode_data(writer));
            if memory > 0 {
                writer.had_messages(memory);
            }
            result
        })
    }

    #[cold]
    #[inline(never)]
    fn had_messages(&mut self, memory: u64) {
        self.memory = self.memory.saturating_add(memory);
        #[cfg(all(feature = "std", feature = "zeroize"))]
        self.keep_found();
    }

    #[cfg(all(feature = "std", feature = "zeroize"))]
    fn keep_found(&mut self) {
        if OUTER.with(|outer| outer.found.replace(false)) {
            self.mark_secret();
        }
    }

    #[inline(never)]
    fn widen(&mut self, start: usize, width: usize) {
        let more = width - usize::from(self.bytes[start]);
        let end = self.bytes.len();
        self.bytes.resize(end + more, 0);
        self.bytes.copy_within(start..end, start + more);
        self.bytes[start] = width as u8;

        #[cfg(feature = "zeroize")]
        if let Some(places) = &mut self.bytes.places {
            for range in places.ranges.iter_mut().filter(|range| range.start > start) {
                *range = range.start + more..range.end + more;
            }
        }
    }

    // Leave room for a few more fields. One byte after a long text would double the buffer.
    pub(super) fn reserve(&mut self, count: usize) {
        if count > self.bytes.capacity() - self.bytes.len() {
            self.bytes.reserve(count + 32);
        }
    }

    #[cold]
    #[inline(never)]
    fn make_room(&mut self, count: usize) {
        let extra = length_of(count as u64) + count;
        self.reserve(extra);

        // `Secret::put` remembers where it started, so nothing can move in there.
        if self.open == NOT_OPEN || self.secret {
            return;
        }

        let width = usize::from(self.bytes[self.open]);
        let length = self.bytes.len() - self.open - width + extra;
        let needed = length_of(length as u64);
        if needed > width {
            self.widen(self.open, needed);
        }
    }

    #[inline(never)]
    fn put_length(&mut self, start: usize) {
        let width = usize::from(self.bytes[start]);
        let length = self.bytes.len() - start - width;
        let needed = length_of(length as u64);
        if needed > width {
            self.widen(start, needed);
        }

        let mut left = length;
        for byte in &mut self.bytes[start..start + needed - 1] {
            *byte = left as u8 | 0x80;
            left >>= 7;
        }
        self.bytes[start + needed - 1] = left as u8;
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

    // A table would keep a copy of the secret.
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
        if self.packs::<T>(values.len()) && !self.are_big(values)? {
            return self.table_rows(values);
        }

        self.count(values.len(), false)?;
        let Some((first, more)) = values.split_first() else {
            return Ok(());
        };
        let start = self.bytes.len();
        first.put_in(self)?;
        self.expect(start, more.len());
        more.iter().try_for_each(|value| value.put_in(self))
    }

    fn are_big<T: Encode>(&mut self, values: &[T]) -> Result<bool, PakError> {
        if const { T::SLOTS.groups == 0 || T::SLOTS.streams > 0 } {
            return Ok(false);
        }
        // The lists in this item would measure their own items again, and that doubles with every level.
        if self.measures {
            return Ok(false);
        }

        // With a length open `widen` can move the bytes, and then we cut off the wrong ones.
        let open = mem::replace(&mut self.open, NOT_OPEN);
        self.measures = true;
        let few = [values.first(), values.get(values.len() / 2), values.last()];
        let mut are_big = Ok(true);
        for value in few.into_iter().flatten() {
            are_big = self.length_apart(value).map(|length| length >= BIG_ITEM);
            if !matches!(are_big, Ok(true)) {
                break;
            }
        }

        self.measures = false;
        self.open = open;
        are_big
    }

    fn length_apart<T: Encode>(&mut self, value: &T) -> Result<usize, PakError> {
        let (start, skipped) = (self.bytes.len(), self.skipped);
        let (memory, items, tables) = (self.memory, self.items, self.tables);
        #[cfg(feature = "zeroize")]
        let secrets = self.bytes.marks();

        let written = value.put_in(self);
        let length = self.bytes.len() - start + (self.skipped - skipped);
        self.bytes.truncate(start);
        #[cfg(feature = "zeroize")]
        self.bytes.go_back(secrets);
        self.skipped = skipped;
        (self.memory, self.items, self.tables) = (memory, items, tables);
        written.map(|()| length)
    }

    #[inline]
    fn expect(&mut self, start: usize, more: usize) {
        let each = self.bytes.len() - start;
        if each > 64 && more > 0 && !self.skips {
            let each = each + each / 32;
            let most = self.bytes.len().max(MOST_AHEAD);
            self.bytes.reserve(each.saturating_mul(more).min(most));
        }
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
        table.measures = self.measures;
        table.skips = self.skips;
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

        self.tables = self.tables.max(16 * TABLE_MEMORY);

        if let Some(lanes) = N::lanes(values) {
            let blocks = Blocks::list(lanes);
            write_numbers(&blocks, N::LIST, self);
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
        if value < 128 {
            self.byte(value as u8);
        } else if self.skips {
            self.skipped += length_of(value);
        } else {
            long_varint(&mut self.bytes, value);
        }
    }

    /// Writes zigzag LEB128, so small negative numbers stay small too.
    #[inline]
    pub fn signed(&mut self, value: i64) {
        self.unsigned(((value << 1) ^ (value >> 63)) as u64);
    }

    /// Writes a `u128` as LEB128.
    #[inline]
    pub fn unsigned_wide(&mut self, mut value: u128) {
        if value < 128 {
            return self.byte(value as u8);
        }
        if self.skips {
            self.skipped += (128 - (value | 1).leading_zeros() as usize).div_ceil(7);
            return;
        }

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
        if self.skips {
            self.skipped += length_of(bytes.len() as u64) + bytes.len();
            return;
        }

        if bytes.len() > 127 {
            self.make_room(bytes.len());
        }
        varint(&mut self.bytes, bytes.len() as u64);
        self.bytes.extend_from_slice(bytes);
    }

    #[inline]
    pub(super) fn byte(&mut self, byte: u8) {
        if self.skips {
            self.skipped += 1;
        } else {
            self.bytes.push(byte);
        }
    }

    #[inline]
    pub(super) fn fixed(&mut self, bytes: &[u8]) {
        if self.skips {
            self.skipped += bytes.len();
        } else {
            self.bytes.extend_from_slice(bytes);
        }
    }
}
impl Sink for Writer {
    type Outer = ();

    #[inline]
    fn sized(
        &mut self,
        put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        struct Undo<'a> {
            writer: &'a mut Writer,
            start: usize,
            outer: usize,
            items: u64,
            skipped: usize,
        }
        impl Drop for Undo<'_> {
            fn drop(&mut self) {
                self.writer.bytes.truncate(self.start);
                self.writer.open = self.outer;
                self.writer.items = self.items;
                self.writer.skipped = self.skipped;
            }
        }

        let start = self.bytes.len();
        let skipped = self.skipped;
        self.byte(1);
        let outer = mem::replace(&mut self.open, start);
        let undo = Undo {
            items: self.items,
            skipped,
            writer: self,
            start,
            outer,
        };
        put(undo.writer)?;
        mem::forget(undo);
        self.open = outer;

        let length = self.bytes.len() - start + (self.skipped - skipped) - 1;
        if self.skips {
            self.skipped += length_of(length as u64) - 1;
        } else if length < 128 {
            self.bytes[start] = length as u8;
        } else {
            self.put_length(start);
        }
        Ok(())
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
            self.byte(tag as u8);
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

        if const { !T::BYTE } {
            self.items += values.len() as u64;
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

        self.items += count as u64;
        self.charge(item.saturating_mul(count));
        let mut entries = entries;
        self.deeper::<E::Row>(|writer| {
            if !writer.packs::<E::Row>(count) {
                writer.count(count, false)?;
                let start = writer.bytes.len();
                if let Some(first) = entries.next() {
                    first.put_entry(writer)?;
                    writer.expect(start, count - 1);
                }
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
        self.fixed(bytes);
        Ok(())
    }
}
