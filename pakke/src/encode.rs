#[cfg(feature = "zeroize")]
pub use super::buffer::Buffer;
use super::{
    CALL_MEMORY, Encode, Entry, FREE_MEMORY, FitsIn, ITEMS, Limited, Limits, Longest,
    MEMORY_PER_BYTE, MessageMax, Number, PADDING, PakError, PakReason, SentBytes, Sink, Slots,
    Weight, Writer, deeper, levels,
    limits::part_of_rows,
    own_levels, slot,
    table::{
        self, Columns, TABLE_MEMORY,
        plan::{Blocks, SPLITS, write_list},
        write::{At, How, Table, Used},
    },
    weigh::seen,
    within,
};
use alloc::{string::String, vec::Vec};
#[cfg(feature = "std")]
use core::cell::Cell;
use core::{any::type_name, mem};

#[cfg(not(feature = "zeroize"))]
pub type Buffer = Vec<u8>;

/// Encodes one message into a `Vec<u8>` or, for secrets, a `PakSecretBytes` that wipes itself on drop.
/// Borrow either as `&[u8]`. To reuse a buffer see [`encode_into`](crate::encode_into()).
///
/// You can send `"Katten"` for a `String` and `&players[10..20]` for a `Vec<Player>`. For a
/// `Vec<u8>`, send `&numbers[..]` because the array encoding omits the length.
///
/// Pakke can pack a list by column, storing repeated ids once and preserving every bit of
/// `f32` and `f64` values. Use [`PakFixed`](crate::PakFixed) to round a float on purpose.
///
/// `max_len` counts bytes of UTF8 on encode and decode.
///
/// ```rust
/// use pakke::Pak;
///
/// #[derive(Pak)]
/// struct Player {
///     #[pak(max_len = 32)]
///     name: String,
///     score: u32,
/// }
///
/// let player = Player {
///     name: "ø".repeat(17),
///     score: 85,
/// };
///
/// assert!(pakke::encode(&player).is_err());
/// ```
#[inline]
#[track_caller]
pub fn encode<T: Message + ?Sized>(value: &T) -> Result<T::Sent, (PakError, String)> {
    match encode_sent(value) {
        Ok(bytes) => Ok(bytes),
        Err(error) => Err(error.reported("encode", type_name::<T>())),
    }
}

/// Encodes a value for signing or hashing. Use this on both ends for the same bytes across pakke versions.
///
/// Send the value with [`encode`], since pakke can change how it packs lists between versions.
/// For signing, pakke skips the message type's `max_len` and `max_items` and omits padding,
/// so [`decode`](crate::decode()) can reject the signing bytes for size or memory use.
///
/// Pakke rejects `HashMap` and `HashSet` because iteration order can vary, and `SystemTime` because
/// of rounding. Pakke encodes every float bit, so `-0.0` differs from `0.0` and two NaNs can differ.
///
/// An [`encode`] inside your own `impl Encode` uses the signing format only with `std`.
/// It checks the inner message's limits either way.
///
/// Your type isn't in the bytes, so sign a tuple like `("invite", &invite)` if a key signs different things.
#[track_caller]
pub fn encode_to_sign<T: Message + ?Sized>(value: &T) -> Result<T::Sent, (PakError, String)> {
    let mut writer = Writer::new(Buffer::with_capacity(value.first_capacity()), 0);
    writer.effort = Effort::Rows;
    writer.signing = true;

    match encode_with(value, writer) {
        Ok(bytes) => Ok(bytes),
        Err(error) => Err(error.reported("encode_to_sign", type_name::<T>())),
    }
}

#[inline]
pub fn encode_sent<T: Message + ?Sized>(value: &T) -> Result<T::Sent, PakError> {
    let writer = Writer::new(Buffer::with_capacity(value.first_capacity()), 0);
    encode_with(value, writer)
}

/// Appends the message to `header`. Keep secrets out of the header because the first reserve
/// can copy the header without wiping the original.
pub fn encode_after<T: Message + ?Sized>(
    mut header: Vec<u8>,
    value: &T,
) -> Result<T::Sent, PakError> {
    let start = header.len();
    header.reserve(value.first_capacity());

    #[cfg(feature = "zeroize")]
    let header = Buffer::after(header);
    encode_with(value, Writer::new(header, start))
}

#[inline]
fn encode_with<T: Message + ?Sized>(value: &T, mut writer: Writer) -> Result<T::Sent, PakError> {
    encode_or_undo(value, &mut writer)?;

    #[cfg(feature = "zeroize")]
    let bytes = {
        let undeclared = writer.has_undeclared_secret::<T>();
        let bytes = writer.bytes.into_vec();
        if undeclared {
            drop(crate::PakSecretBytes::from(bytes));
            return Err(undeclared_secret());
        }
        bytes
    };
    #[cfg(not(feature = "zeroize"))]
    let bytes = writer.bytes;
    Ok(T::Sent::from_vec(bytes))
}

#[cfg(feature = "zeroize")]
#[cold]
fn undeclared_secret() -> PakError {
    let msg = "the encoder wrote a secret to a plain `Vec<u8>`. Set `type Bytes = PakSecretBytes` in your handwritten `impl Encode`";
    PakReason::UnsaidSecret { msg }.into()
}

/// Appends a message to `bytes`. On error you keep the original contents.
/// Call `bytes.clear()` between messages to reuse the allocation. For secrets use `PakSecretBytes`.
///
/// Packing a list can use more space than the final message. Long lists of structs need temporary buffers.
#[track_caller]
pub fn encode_into<T: Message<Sent: FitsIn<B>> + ?Sized, B: SentBytes>(
    bytes: &mut B,
    value: &T,
) -> Result<(), (PakError, String)> {
    let bytes = bytes.as_vec();
    let start = bytes.len();
    let buffer = match bytes.capacity() {
        0 => Vec::with_capacity(value.first_capacity()),
        _ => mem::take(bytes),
    };
    #[cfg(feature = "zeroize")]
    let buffer = Buffer::reused(buffer);
    let mut output = Output {
        owner: bytes,
        writer: Writer::new(buffer, start),
    };

    match encode_or_undo(value, &mut output.writer) {
        #[cfg(feature = "zeroize")]
        Ok(()) if output.writer.has_undeclared_secret::<T>() => {
            output.writer.undo();
            Err(undeclared_secret().reported("encode", type_name::<T>()))
        }
        Ok(()) => Ok(()),
        Err(error) => Err(error.reported("encode", type_name::<T>())),
    }
}

/// Returns the number of bytes [`encode`] would write and checks the same limits.
#[track_caller]
pub fn encoded_len<T: Message + ?Sized>(value: &T) -> Result<usize, (PakError, String)> {
    measured::<T>("encoded_len", |writer| value.encode_root(writer))
}

#[track_caller]
pub fn measured<T: Message + ?Sized>(
    operation: &'static str,
    put: impl FnOnce(&mut Writer) -> Result<(), PakError>,
) -> Result<usize, (PakError, String)> {
    let measured = without_memory_charge(|| -> Result<_, PakError> {
        let mut writer = Writer::new(Buffer::default(), 0);
        writer.count_only = true;
        or_undo(&mut writer, put)?;
        #[cfg(feature = "zeroize")]
        if writer.has_undeclared_secret::<T>() {
            return Err(undeclared_secret());
        }
        Ok(writer.position())
    });
    match measured {
        Ok(length) => Ok(length),
        Err(error) => Err(error.reported(operation, type_name::<T>())),
    }
}

// Even a plain message needs wiping when encoded inside a secret.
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
    max: MessageMax,
    put: impl FnMut(&mut Writer) -> Result<(), PakError>,
) -> Result<Vec<u8>, (PakError, String)> {
    let mut writer = Writer::new(Buffer::default(), 0);
    if let Err(error) = or_undo(&mut writer, |writer| encode_limited::<T>(writer, max, put)) {
        return Err(error.reported("encode", type_name::<T>()));
    }

    #[cfg(feature = "zeroize")]
    let bytes = writer.bytes.into_vec();
    #[cfg(not(feature = "zeroize"))]
    let bytes = writer.bytes;
    Ok(bytes)
}

/// [`encode`] accepts any [`Encode`], a slice of them or a `str`.
#[diagnostic::on_unimplemented(
    message = "pakke can't send `{Self}`",
    note = "use `#[derive(Pak)]` on your own type"
)]
pub trait Message: sealed::Sealed {
    /// The buffer type from [`encode`], [`Encode::Bytes`] for a sized value.
    type Sent: SentBytes;

    #[doc(hidden)]
    fn first_capacity(&self) -> usize;

    #[doc(hidden)]
    fn encode_root(&self, writer: &mut Writer) -> Result<(), PakError>;

    #[doc(hidden)]
    fn longest_root(&self, writer: &mut Writer) -> Result<(), PakError>;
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
        encode_limited::<T>(writer, self.message_max(), |writer| self.put_in(writer))
    }

    fn longest_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        let levels = const { own_levels::<T>() };
        encode_once(writer, levels, &mut |writer| {
            self.put_in(&mut Longest { writer })
        })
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

    fn longest_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        Message::longest_root(&self, writer)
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

    fn longest_root(&self, writer: &mut Writer) -> Result<(), PakError> {
        Message::longest_root(&self, writer)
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

struct Output<'a> {
    owner: &'a mut Vec<u8>,
    writer: Writer,
}
impl Drop for Output<'_> {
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
    max: MessageMax,
    mut put: impl FnMut(&mut Writer) -> Result<(), PakError>,
) -> Result<(), PakError> {
    let levels = const { own_levels::<T>() };
    if writer.signing {
        return encode_once(writer, levels, &mut put);
    }

    writer.max_bytes = max.bytes;
    let mut result = encode_once(writer, levels, &mut put);
    if let Err(error) = &result
        && error.is_too_long()
    {
        writer.undo();
        writer.effort = Effort::Rows;
        result = encode_once(writer, levels, &mut put);
    }

    if let Err(error) = result {
        return Err(match writer.is_over && error.is_over() {
            true => PakReason::MessageTooLong { max: max.bytes }.into(),
            false => error,
        });
    }
    if writer.trusted {
        return Ok(());
    }
    if writer.position() > max.bytes {
        return Err(PakReason::MessageTooLong { max: max.bytes }.into());
    }
    let items = usize::try_from(writer.items).unwrap_or(usize::MAX);
    within(items, max.items, ITEMS)
}

#[inline]
fn encode_once(
    writer: &mut Writer,
    _levels: usize,
    put: &mut impl FnMut(&mut Writer) -> Result<(), PakError>,
) -> Result<(), PakError> {
    #[cfg(feature = "std")]
    let nested = OUTER.with(|outer| {
        let nested = outer.depth.get() != IDLE;
        #[cfg(feature = "zeroize")]
        if !nested {
            outer.nested_secret.set(false);
        }
        nested
    });
    #[cfg(not(feature = "std"))]
    let nested = false;

    #[cfg(feature = "std")]
    if nested {
        start_nested(writer, _levels)?;
    }
    #[cfg(feature = "zeroize")]
    if writer.secret {
        writer.mark_secret();
    }

    put(writer)?;
    if nested || (writer.memory | writer.tables as u64) > FREE_MEMORY as u64 / 2 {
        writer.pad_for_memory()?;
    }
    Ok(())
}

#[cfg(feature = "std")]
struct Outer {
    depth: Cell<usize>,
    memory: Cell<u64>,
    longer: Cell<usize>,
    secret: Cell<bool>,
    trusted: Cell<bool>,
    rules: Cell<Rules>,
    #[cfg(feature = "zeroize")]
    nested_secret: Cell<bool>,
}
#[cfg(feature = "std")]
const IDLE: usize = usize::MAX;
#[cfg(feature = "std")]
std::thread_local! {
    static OUTER: Outer = const {
        Outer {
            depth: Cell::new(IDLE),
            memory: Cell::new(0),
            longer: Cell::new(0),
            secret: Cell::new(false),
            trusted: Cell::new(false),
            rules: Cell::new(Rules::NONE),
            #[cfg(feature = "zeroize")]
            nested_secret: Cell::new(false),
        }
    };
}

#[cfg(feature = "std")]
pub fn trusting<R>(run: impl FnOnce() -> R) -> R {
    OUTER.with(|outer| crate::same_program::trusting(&outer.trusted, run))
}

fn without_memory_charge<R>(run: impl FnOnce() -> R) -> R {
    #[cfg(feature = "std")]
    let before = OUTER.with(|outer| (outer.memory.get(), outer.longer.get()));
    let result = run();
    #[cfg(feature = "std")]
    OUTER.with(|outer| {
        outer.memory.set(before.0);
        outer.longer.set(before.1);
    });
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
fn start_nested(writer: &mut Writer, levels: usize) -> Result<(), PakError> {
    OUTER.with(|outer| {
        writer.trusted = outer.trusted.replace(writer.trusted);
        #[cfg(feature = "zeroize")]
        {
            writer.bytes.outer_secret = outer.nested_secret.replace(false);
        }

        writer.depth = deeper(outer.depth.get(), levels)?;
        writer.secret = outer.secret.get();
        let rules = outer.rules.get();
        writer.signing |= rules.signing;
        writer.effort = writer.effort.min(rules.effort);
        Ok(())
    })
}

#[cfg(feature = "zeroize")]
#[cold]
pub fn has_nested_secret() -> bool {
    #[cfg(feature = "std")]
    return OUTER.with(|outer| outer.nested_secret.get());
    #[cfg(not(feature = "std"))]
    false
}

#[cfg(feature = "zeroize")]
#[cold]
pub fn propagate_secret(_outer_secret: bool) -> bool {
    #[cfg(feature = "std")]
    return OUTER.with(|outer| {
        let secret = outer.nested_secret.get() || _outer_secret;
        outer.nested_secret.set(secret && outer.depth.get() != IDLE);
        secret
    });
    #[cfg(not(feature = "std"))]
    false
}

#[cfg(feature = "std")]
#[inline]
pub fn foreign<R>(
    depth: usize,
    secret: bool,
    rules: Rules,
    run: impl FnOnce() -> R,
) -> (R, Nested) {
    struct Restore<'a> {
        outer: &'a Outer,
        depth: usize,
        memory: u64,
        longer: usize,
        secret: bool,
        trusted: bool,
        rules: Rules,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.outer.depth.set(self.depth);
            self.outer.memory.set(self.memory);
            self.outer.longer.set(self.longer);
            self.outer.secret.set(self.secret);
            self.outer.trusted.set(self.trusted);
            self.outer.rules.set(self.rules);
        }
    }

    OUTER.with(|outer| {
        let restore = Restore {
            outer,
            depth: outer.depth.replace(depth),
            memory: outer.memory.replace(0),
            longer: outer.longer.replace(0),
            secret: outer.secret.get(),
            trusted: outer.trusted.get(),
            rules: outer.rules.replace(rules),
        };
        outer.secret.set(secret || restore.secret);

        let result = run();
        let nested = Nested {
            memory: outer.memory.get(),
            longer: outer.longer.get(),
        };
        (result, nested)
    })
}
#[cfg(not(feature = "std"))]
#[inline]
pub fn foreign<R>(_: usize, _: bool, _: Rules, run: impl FnOnce() -> R) -> (R, Nested) {
    (run(), Nested::default())
}

const NOT_OPEN: usize = usize::MAX;

const ROWS_PER_CHECK: usize = 256;
const MANY_ITEMS: usize = 256;
const TOO_MANY_ITEMS: usize = 4096;
const RESERVE_AHEAD: usize = 16 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Packing {
    Table,
    Rows,
    FewItems,
}

/// Never retry a list at the same effort. Trying both rows and a table doubles the work
/// at each level, and the sender picks the depth. See `MOST_WRITES`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Effort {
    #[default]
    Rows,
    Once,
    Compare,
    Alone,
}
impl Effort {
    pub fn in_table(self) -> Self {
        match self {
            Self::Rows => Self::Rows,
            Self::Once | Self::Compare => Self::Once,
            Self::Alone => Self::Compare,
        }
    }
}
#[cfg(test)]
pub const MOST_WRITES: usize = 4;

#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "std"), allow(dead_code))]
pub struct Rules {
    pub effort: Effort,
    pub signing: bool,
}
impl Rules {
    pub const NONE: Self = Self {
        effort: Effort::Alone,
        signing: false,
    };
}

#[derive(Default)]
pub struct Nested {
    pub memory: u64,
    pub longer: usize,
}

#[derive(Default)]
pub struct ListSizes {
    pub in_rows: usize,
    pub alone: [usize; SPLITS],
    pub has_streams: bool,
    pub runs_code: bool,
    pub is_sparse: bool,
    pub chunks: usize,
}
impl ListSizes {
    pub fn add(&mut self, bytes: usize) {
        self.in_rows += bytes;
        for alone in &mut self.alone {
            *alone += bytes;
        }
    }
}

pub struct Spare {
    pub columns: Columns,
    pub count_only: bool,
    pub table: Table,
}

type Put<'a> = &'a mut dyn FnMut(&mut Writer) -> Result<(), PakError>;

struct Mark {
    position: usize,
    bytes: usize,
    skipped: usize,
    memory: u64,
    items: u64,
    tables: usize,
    #[cfg(feature = "zeroize")]
    marks: super::buffer::Marks,
}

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
            effort: Effort::Alone,
            longer: 0,
            skips: 0,
            signing: false,
            longest: false,
            trusted: false,
            count_only: false,
            skipped: 0,
            limits: None,
            max_bytes: usize::MAX,
            is_over: false,
            sizes: ListSizes::default(),
            has_few_items: false,
            spare: None,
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
        self.is_over = false;
        self.restore_outer();
    }

    fn restore_outer(&mut self) {
        #[cfg(feature = "std")]
        OUTER.with(|outer| {
            if outer.depth.get() != IDLE {
                self.trusted = outer.trusted.replace(self.trusted);
                #[cfg(feature = "zeroize")]
                outer
                    .nested_secret
                    .set(self.bytes.outer_secret || self.bytes.is_secret());
            }
        });
    }

    #[cold]
    #[inline(never)]
    fn pad_for_memory(&mut self) -> Result<(), PakError> {
        let memory = self.memory.saturating_add(self.tables as u64);
        let needed = memory.saturating_sub(FREE_MEMORY as u64);
        let needed = needed.div_ceil(MEMORY_PER_BYTE as u64);
        if memory == u64::MAX || needed > isize::MAX as u64 {
            return Err(PakReason::TooMuchMemory { max: usize::MAX }.into());
        }

        self.restore_outer();
        #[cfg(feature = "std")]
        OUTER.with(|outer| {
            // With zero memory we skip `charge_nested`, which also marks nested secrets.
            #[cfg(feature = "zeroize")]
            let memory = memory.max(outer.nested_secret.get().into());
            outer.memory.set(outer.memory.get().saturating_add(memory));
            outer.longer.set(outer.longer.get() + self.longer);
        });

        let end = self.start.saturating_add(needed as usize);
        let length = self.bytes.len() + self.skipped;
        // Padding depends on Rust type sizes, so signing it would break across platforms.
        if end <= length || self.signing {
            return Ok(());
        }

        if self.count_only {
            self.skipped += PADDING.len().max(end - length);
        } else {
            self.bytes.extend_from_slice(PADDING);
            self.bytes.resize(end.max(self.bytes.len()), 0);
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn is_secret(&self) -> bool {
        self.secret
    }

    /// Bytes written so far. The count can restart at 0 for each column of a packed list.
    /// Pakke can shift bytes written by a handwritten encoder to make room for the length.
    pub fn position(&self) -> usize {
        self.bytes.len() - self.start + self.skipped
    }

    #[cfg(feature = "zeroize")]
    #[inline]
    fn has_undeclared_secret<T: Message + ?Sized>(&self) -> bool {
        !<T::Sent as SentBytes>::SECRET && self.bytes.is_secret() && !self.secret
    }

    #[cfg(feature = "zeroize")]
    pub(super) fn mark_secret(&mut self) {
        self.bytes.mark_secret();
    }

    #[inline]
    pub(super) fn custom<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(T::MEMORY.max(CALL_MEMORY));
        // A handwritten impl can write a password as plain text. Only `Bytes` tells us to wipe it.
        #[cfg(feature = "zeroize")]
        if const { <T::Bytes as SentBytes>::SECRET } {
            self.mark_secret();
        }
        self.deeper::<T>(|writer| {
            let (depth, secret, rules) = (writer.depth, writer.secret, writer.rules());
            let (result, nested) = foreign(depth, secret, rules, || value.encode_data(writer));
            writer.longer += nested.longer;
            if nested.memory > 0 {
                writer.charge_nested(nested.memory);
            }
            result
        })
    }

    #[cold]
    #[inline(never)]
    fn charge_nested(&mut self, memory: u64) {
        self.memory = self.memory.saturating_add(memory);
        #[cfg(all(feature = "std", feature = "zeroize"))]
        self.mark_nested_secret();
    }

    #[cfg(all(feature = "std", feature = "zeroize"))]
    fn mark_nested_secret(&mut self) {
        if OUTER.with(|outer| outer.nested_secret.replace(false)) {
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

        // Moving bytes here would invalidate the start offset in `Secret::put`.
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

        let mut remaining = length;
        for byte in &mut self.bytes[start..start + needed - 1] {
            *byte = remaining as u8 | 0x80;
            remaining >>= 7;
        }
        self.bytes[start + needed - 1] = remaining as u8;
    }

    #[inline]
    fn rows<Row: Encode>(
        &mut self,
        put: impl FnOnce(&mut Self) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        let put = part_of_rows!(Row, self, self.deeper::<Row>(put));
        put.map_err(PakError::in_item::<Row>)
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
        count >= T::MIN_ROWS && self.effort > Effort::Rows && !self.secret
    }

    #[inline]
    pub(super) fn count(&mut self, count: usize, packed: bool) -> Result<(), PakError> {
        match (count as u64).checked_mul(2) {
            Some(twice) => self.unsigned(twice + u64::from(packed)),
            None => return Err(PakError::too_long()),
        }
        Ok(())
    }

    pub(super) fn put_rows<T: Encode>(&mut self, values: &[T]) -> Result<(), PakError> {
        match self.packing(values) {
            Packing::Table => self.table_rows(values),
            Packing::Rows if self.packs::<T>(values.len()) => {
                self.skipping(|writer| writer.write_rows(values))
            }
            Packing::Rows => self.write_rows(values),
            Packing::FewItems => self.few_items(|writer| writer.write_rows(values)),
        }
    }

    pub(super) fn packing<T: Encode>(&self, values: &[T]) -> Packing {
        let is_long = self.packs::<T>(values.len());
        if const { T::SLOTS.groups == 0 } {
            return if is_long {
                Packing::Table
            } else {
                Packing::Rows
            };
        }
        let is_second = self.effort < Effort::Alone;
        let stays = values.len() < 2 || self.has_few_items || is_second || self.secret;
        if !is_long && stays || self.skips > 0 || self.effort == Effort::Once {
            return Packing::Rows;
        }

        let (mut are_large, mut has_more, mut items) = (true, false, values.len());
        for value in values {
            let mut weight = Weight::row::<T>(match is_long {
                true => MANY_ITEMS,
                false => TOO_MANY_ITEMS - items,
            });
            value.weigh(&mut weight);
            are_large &= weight.is_large();
            has_more |= weight.has_more;
            items += weight.items;

            if is_long && !are_large {
                return Packing::Table;
            }
            if !is_long && items >= TOO_MANY_ITEMS {
                return Packing::Rows;
            }
        }
        if !is_long && items < MANY_ITEMS {
            return match has_more {
                true => Packing::Rows,
                false => Packing::FewItems,
            };
        }
        match are_large {
            true => Packing::Rows,
            false => Packing::Table,
        }
    }

    pub(super) fn few_items<R>(&mut self, put: impl FnOnce(&mut Self) -> R) -> R {
        self.has_few_items = true;
        let result = put(self);
        self.has_few_items = false;
        result
    }

    fn skipping<R>(&mut self, put: impl FnOnce(&mut Self) -> R) -> R {
        let outer = self.skips;
        self.skips = outer.saturating_sub(1);
        let result = put(self);
        self.skips = outer;
        result
    }

    fn write_rows<T: Encode>(&mut self, values: &[T]) -> Result<(), PakError> {
        self.count(values.len(), false)?;
        seen(values.len());
        let Some((first, more)) = values.split_first() else {
            return Ok(());
        };
        let start = self.bytes.len();
        first.put_in(self)?;
        self.reserve_rows(start, more.len());
        if more.len() < ROWS_PER_CHECK {
            return more.iter().try_for_each(|value| value.put_in(self));
        }
        for values in more.chunks(ROWS_PER_CHECK) {
            values.iter().try_for_each(|value| value.put_in(self))?;
            self.check_bytes()?;
        }
        Ok(())
    }

    #[inline]
    fn check_bytes(&mut self) -> Result<(), PakError> {
        if self.position() > self.max_bytes {
            return self.over();
        }
        Ok(())
    }

    #[cold]
    fn over(&mut self) -> Result<(), PakError> {
        if is_trusted() {
            return Ok(());
        }
        self.is_over = true;
        Err(PakReason::MessageTooLong {
            max: self.max_bytes,
        }
        .into())
    }

    fn rules(&self) -> Rules {
        Rules {
            effort: self.effort,
            signing: self.signing,
        }
    }

    fn mark(&self) -> Mark {
        Mark {
            position: self.position(),
            bytes: self.bytes.len(),
            skipped: self.skipped,
            memory: self.memory,
            items: self.items,
            tables: self.tables,
            #[cfg(feature = "zeroize")]
            marks: self.bytes.marks(),
        }
    }

    fn rewind(&mut self, to: &Mark) {
        self.bytes.truncate(to.bytes);
        #[cfg(feature = "zeroize")]
        self.bytes.restore_marks(to.marks);
        self.skipped = to.skipped;
        (self.memory, self.items, self.tables) = (to.memory, to.items, to.tables);
    }

    fn cut(&mut self, from: &Mark, to: &Mark) {
        #[cfg(feature = "zeroize")]
        self.bytes.cut(from.bytes, to.bytes, &from.marks, &to.marks);
        #[cfg(not(feature = "zeroize"))]
        self.bytes.drain(from.bytes..to.bytes);
        self.skipped -= to.skipped - from.skipped;
    }

    fn shorter(&mut self, count: usize, pack: Put<'_>, rows: Put<'_>) -> Result<(), PakError> {
        // `widen` would move the bytes and invalidate the offset we use to truncate the buffer.
        let open = mem::replace(&mut self.open, NOT_OPEN);
        let max_bytes = mem::replace(&mut self.max_bytes, usize::MAX);
        let result = self.write_shorter(count, pack, rows);
        (self.open, self.max_bytes) = (open, max_bytes);

        result?;
        self.check_bytes()
    }

    fn write_shorter(
        &mut self,
        count: usize,
        pack: Put<'_>,
        rows: Put<'_>,
    ) -> Result<(), PakError> {
        let before = self.mark();
        let outer = mem::take(&mut self.sizes);
        let packed = pack(self);
        let sizes = mem::replace(&mut self.sizes, outer);
        if sizes.is_sparse {
            self.rewind(&before);
            return self.with_effort(self.effort.in_table(), rows);
        }
        packed?;

        // Without thread locals a nested `encode` starts at full effort on every retry.
        if cfg!(not(feature = "std")) && sizes.runs_code {
            return Ok(());
        }

        let size = self.position() - before.position;
        let with_count = length_of(2 * count as u64);
        let in_rows = sizes.in_rows + with_count;
        let (skips, alone) = (0..)
            .zip(sizes.alone)
            .min_by_key(|&(_, size)| size)
            .unwrap_or((0, usize::MAX));
        let packs_alone = self.effort == Effort::Alone
            && !sizes.has_streams
            && alone + with_count < size.min(in_rows);
        if size <= in_rows && !packs_alone {
            return Ok(());
        }
        if self.effort == Effort::Once {
            self.longer += size - in_rows;
            return Ok(());
        }

        let effort = match packs_alone {
            true => Effort::Compare,
            false => Effort::Rows,
        };
        let mut rows = |writer: &mut Self| {
            let outer = mem::replace(&mut writer.skips, skips);
            let written = rows(writer);
            writer.skips = outer;
            written
        };
        // Another chunk may have stopped counting early, or user code may fail on retry.
        // In either case keep the table until we've written the rows.
        if size > in_rows && sizes.chunks == 1 && !sizes.runs_code {
            self.rewind(&before);
            return self.with_effort(effort, &mut rows);
        }

        let after = self.mark();
        (self.memory, self.items, self.tables) = (before.memory, before.items, before.tables);
        let written = self.with_effort(effort, &mut rows);
        if written.is_err() || self.position() - after.position >= size {
            self.rewind(&after);
            return Ok(());
        }
        self.cut(&before, &after);
        Ok(())
    }

    fn with_effort(&mut self, effort: Effort, put: Put<'_>) -> Result<(), PakError> {
        let outer = mem::replace(&mut self.effort, effort);
        let written = put(self);
        self.effort = outer;
        written
    }

    #[inline]
    fn reserve_rows(&mut self, start: usize, more: usize) {
        let each = self.bytes.len() - start;
        if each > 64 && more > 0 && !self.count_only {
            let each = each + each / 32;
            let limit = self.bytes.len().max(RESERVE_AHEAD);
            self.bytes.reserve(each.saturating_mul(more).min(limit));
        }
    }

    // Doubling the buffer can ask for twice the message, and the caller keeps that capacity.
    fn reserve_chunks(&mut self, start: usize, chunk: usize, remaining: usize) {
        if self.count_only {
            return;
        }

        let bytes = (self.bytes.len() - start) as u64;
        let estimate = (bytes + bytes / 16).saturating_mul(remaining as u64) / chunk as u64;
        self.bytes
            .reserve(estimate.min(RESERVE_AHEAD as u64) as usize);
    }

    fn table_rows<T: Encode>(&mut self, values: &[T]) -> Result<(), PakError> {
        self.shorter(
            values.len(),
            &mut |writer| {
                let mut chunks = values.chunks(T::CHUNK);
                writer.tables(
                    T::items,
                    T::ITEMS,
                    T::CHUNK,
                    values.len(),
                    &mut |table, at| {
                        let values = chunks.next().unwrap_or_default();
                        if const { T::SLOTS.only_numbers() && !T::FLAT } {
                            return table.extend_blocks(values, at);
                        }
                        T::put_rows(values, table, at)
                    },
                )
            },
            &mut |writer| writer.write_rows(values),
        )
    }

    fn finish(&mut self, table: &Table, columns: Columns) -> Result<usize, PakError> {
        self.sizes.chunks += 1;
        let (start, in_rows) = (self.position(), self.sizes.in_rows);
        let memory = table::write::finish(table, columns, self)?;

        if self.position() - start > self.sizes.in_rows - in_rows {
            self.sizes.in_rows = in_rows + table::rows::length(table, columns);
        }
        Ok(memory)
    }

    fn tables(
        &mut self,
        columns: Columns,
        slots: Slots,
        chunk: usize,
        count: usize,
        put: &mut dyn FnMut(&mut Table, At<'_>) -> Result<(), PakError>,
    ) -> Result<(), PakError> {
        self.count(count, true)?;
        let how = How {
            count_only: self.count_only,
            #[cfg(feature = "zeroize")]
            places: self.bytes.places.is_some(),
            #[cfg(not(feature = "zeroize"))]
            places: false,
            effort: self.effort.in_table(),
        };
        let spare = self.spare.take().filter(|spare| {
            core::ptr::fn_addr_eq(spare.columns, columns) && spare.count_only == how.count_only
        });
        let mut table = match spare {
            Some(spare) => spare.table,
            None => Table::with_rows(slots, count.min(chunk)),
        };
        table.limits = self.limits;

        let mut is_small = true;
        let start = self.bytes.len();
        for index in 0..count.div_ceil(chunk) {
            let used = Used::new(how);
            used.add_rows(count.min(chunk));
            let at = At {
                depth: self.depth,
                used: &used,
            };
            if let Err(error) = put(&mut table, at) {
                self.sizes.is_sparse = used.is_sparse.get();
                return Err(error);
            }

            self.sizes.runs_code |= used.runs_code.get();
            self.memory = self.memory.saturating_add(used.memory.get());
            let memory = self.finish(&table, columns)?;
            self.sizes.in_rows = self.sizes.in_rows.saturating_sub(used.longer.get());
            self.tables = self.tables.max(memory);
            if index == 0 && count > chunk {
                self.reserve_chunks(start, chunk, count - chunk);
            }
            #[cfg(all(feature = "std", feature = "zeroize"))]
            self.mark_nested_secret();
            is_small &= table.clear();
        }

        if is_small {
            self.spare = Some(Spare {
                columns,
                count_only: how.count_only,
                table,
            });
        }
        Ok(())
    }

    pub(super) fn number_rows<N: Number>(
        &mut self,
        rows: usize,
        values: &[N],
    ) -> Result<(), PakError> {
        let mut write_all = |writer: &mut Self| {
            writer.count(rows, false)?;
            seen(values.len());
            N::write_all(values, writer);
            Ok(())
        };
        if !self.packs::<N>(values.len()) {
            return write_all(self);
        }

        if let Some(lanes) = N::lanes(values) {
            if !write_list(&Blocks::list(lanes), N::LIST, rows, self)? {
                return write_all(self);
            }
            self.tables = self.tables.max(16 * TABLE_MEMORY);
            return Ok(());
        }

        self.shorter(
            values.len(),
            &mut |writer| {
                writer.count(rows, true)?;
                writer.tables = writer.tables.max(16 * TABLE_MEMORY);
                let mut table = Table::with_rows(N::SLOTS, values.len());
                table.extend_numbers(values);
                writer.finish(&table, N::items).map(|_| ())
            },
            &mut write_all,
        )
    }

    /// Writes a nested value, counting it against the depth and memory limits.
    #[inline]
    pub fn write<T: Encode>(&mut self, value: &T) -> Result<(), PakError> {
        self.charge(const { slot::<T>() });
        let outer = self.depth;
        self.depth = deeper(outer, const { own_levels::<T>().saturating_sub(1) })?;
        let result = match self.longest {
            true => value.put_in(&mut Longest { writer: self }),
            false => value.put_in(self),
        };

        self.depth = outer;
        result
    }

    /// Writes a length as unsigned LEB128, like the byte count before a string.
    #[inline]
    pub fn length(&mut self, length: usize) {
        self.unsigned(length as u64);
    }

    /// Unsigned LEB128. Values below 128 fit in one byte.
    #[inline]
    pub fn unsigned(&mut self, value: u64) {
        if value < 128 {
            self.byte(value as u8);
        } else if self.count_only {
            self.skipped += length_of(value);
        } else {
            long_varint(&mut self.bytes, value);
        }
    }

    /// Zigzag LEB128. Values from -64 through 63 fit in one byte.
    #[inline]
    pub fn signed(&mut self, value: i64) {
        self.unsigned(((value << 1) ^ (value >> 63)) as u64);
    }

    /// Like [`unsigned`](Self::unsigned) for `u128`.
    #[inline]
    pub fn unsigned_wide(&mut self, mut value: u128) {
        if value < 128 {
            return self.byte(value as u8);
        }
        if self.count_only {
            self.skipped += (128 - (value | 1).leading_zeros() as usize).div_ceil(7);
            return;
        }

        while value >= 0x80 {
            self.bytes.push(value as u8 | 0x80);
            value >>= 7;
        }

        self.bytes.push(value as u8);
    }

    /// Like [`signed`](Self::signed) for `i128`.
    #[inline]
    pub fn signed_wide(&mut self, value: i128) {
        self.unsigned_wide(((value << 1) ^ (value >> 127)) as u128);
    }

    /// Writes the length and then the bytes.
    #[inline]
    pub fn slice(&mut self, bytes: &[u8]) {
        if self.count_only {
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
        if self.count_only {
            self.skipped += 1;
        } else {
            self.bytes.push(byte);
        }
    }

    #[inline]
    pub(super) fn fixed(&mut self, bytes: &[u8]) {
        if self.count_only {
            self.skipped += bytes.len();
        } else {
            self.bytes.extend_from_slice(bytes);
        }
    }
}
impl Limited for Writer {
    #[cfg_attr(fast, inline(always))]
    fn limits(&mut self) -> &mut Option<&'static Limits> {
        &mut self.limits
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
        if self.count_only {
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
    fn unsignable(&mut self, why: impl FnOnce() -> PakError) -> Result<(), PakError> {
        match self.signing {
            true => Err(why()),
            false => Ok(()),
        }
    }

    #[inline]
    fn foreign<R>(&mut self, run: impl FnOnce() -> R) -> R {
        let (result, nested) = foreign(self.depth, self.secret, self.rules(), run);
        self.longer += nested.longer;
        if nested.memory > 0 {
            self.charge_nested(nested.memory);
        }
        result
    }

    fn aside<R>(&mut self, run: impl FnOnce() -> R) -> R {
        let (result, nested) = foreign(self.depth, self.secret, Rules::NONE, run);
        if nested.memory > 0 {
            self.charge_nested(nested.memory);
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

    #[cfg_attr(fast, inline(always))]
    fn text(&mut self, text: &str, _: usize) -> Result<(), PakError> {
        self.check_max(text.len(), "bytes")?;
        self.slice(text.as_bytes());
        Ok(())
    }

    #[inline]
    fn list<T: Encode>(&mut self, values: &[T], item: usize) -> Result<(), PakError> {
        self.check_max(values.len(), "values")?;
        if values.is_empty() {
            return self.count(0, false);
        }

        if const { !T::BYTE } {
            self.items += values.len() as u64;
        }
        self.charge(item.saturating_mul(values.len()));
        self.rows::<T>(|writer| T::put_list(values, writer))
    }

    fn entries<E: Entry>(
        &mut self,
        count: usize,
        entries: impl Iterator<Item = E> + Clone,
        item: usize,
    ) -> Result<(), PakError> {
        self.check_max(count, "values")?;
        if count == 0 {
            return self.count(0, false);
        }

        self.items += count as u64;
        self.charge(item.saturating_mul(count));
        let mut rows = |writer: &mut Self| {
            writer.count(count, false)?;
            seen(count);
            let mut entries = entries.clone();
            let start = writer.bytes.len();
            if let Some(first) = entries.next() {
                first.put_entry(writer)?;
                writer.reserve_rows(start, count - 1);
            }
            for _ in 0..count.div_ceil(ROWS_PER_CHECK) {
                let mut rows = entries.by_ref().take(ROWS_PER_CHECK);
                rows.try_for_each(|entry| entry.put_entry(writer))?;
                writer.check_bytes()?;
            }
            Ok(())
        };
        self.rows::<E::Row>(|writer| {
            if !writer.packs::<E::Row>(count) {
                return rows(writer);
            }
            if (writer.skips > 0 || writer.effort == Effort::Once)
                && const { E::Row::SLOTS.groups > 0 }
            {
                return writer.skipping(rows);
            }

            let mut pack = |writer: &mut Self| {
                let mut entries = entries.clone();
                writer.tables(
                    E::Row::items,
                    E::Row::ITEMS,
                    E::Row::CHUNK,
                    count,
                    &mut |table, at| {
                        let mut rows = entries.by_ref().take(E::Row::CHUNK);
                        rows.try_for_each(|entry| entry.put_row(table, at))
                    },
                )
            };
            writer.shorter(count, &mut pack, &mut rows)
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
