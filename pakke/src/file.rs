use super::{
    Encode, Pak, PakChange, PakError, PakReason, SentBytes,
    cache::sum,
    crc::crc32,
    decode::read_varint,
    encode::{encode_sent, length_of},
    memory_budget,
    old_shape::{read_current, read_file},
    shape,
    shape::{FORMAT, last_names},
    types::Budget,
};
use alloc::{format, string::String, vec::Vec};
use core::any::type_name;

/// Text never has an `ff` in it.
pub const START: &[u8] = b"\xffpak";

pub const SUM: usize = 4;

const CACHE: u8 = 0xff;

const TEXT_MEMORY: usize = 16;

/// The bytes for a file that [`load`] can still read after you've changed your types.
///
/// It puts the [`shape`](crate::shape()) of your type in front of the message, a few hundred bytes for
/// most of them. For thousands of rows keep that next to them once, see
/// [`old_shape`](crate::old_shape()).
#[track_caller]
pub fn save<T: Encode>(value: &T) -> Result<T::Bytes, (PakError, String)> {
    match save_plain(value) {
        Ok(file) => Ok(file),
        Err(error) => Err(error.reported("save", type_name::<T>())),
    }
}

pub fn save_plain<T: Encode>(value: &T) -> Result<T::Bytes, PakError> {
    put_front(value, &pack(&shape::<T>()))
}

/// Like [`save`] for something you can make again, with 18 bytes in place of the shape.
///
/// Once the type has changed [`load`] fails with [`PakReason::OldCache`], also with a `was`. Another limit is still
/// fine when what's in there fits.
#[track_caller]
pub fn save_cache<T: Encode>(value: &T) -> Result<T::Bytes, (PakError, String)> {
    let mut front = format!("format {FORMAT}\n").into_bytes();
    front.push(CACHE);
    front.extend_from_slice(&sum::<T>().to_le_bytes());

    match put_front(value, &front) {
        Ok(file) => Ok(file),
        Err(error) => Err(error.reported("save_cache", type_name::<T>())),
    }
}

fn put_front<T: Encode>(value: &T, shape: &[u8]) -> Result<T::Bytes, PakError> {
    let message = encode_sent(value)?;
    let rest = length_of(shape.len() as u64) + shape.len() + message.len() + SUM;

    let mut file = Vec::with_capacity(START.len() + length_of(rest as u64) + rest);
    file.extend_from_slice(START);
    put_length(&mut file, rest);
    put_length(&mut file, shape.len());
    file.extend_from_slice(shape);
    file.extend_from_slice(&message);
    file.extend_from_slice(&crc32(&file).to_le_bytes());
    Ok(SentBytes::from_vec(file))
}

fn put_length(file: &mut Vec<u8>, length: usize) {
    let mut left = length;
    while left >= 0x80 {
        file.push(left as u8 | 0x80);
        left >>= 7;
    }
    file.push(left as u8);
}

fn pack(shape: &str) -> Vec<u8> {
    let (first, rest) = shape.split_once('\n').unwrap_or((shape, ""));
    let mut packed = Vec::with_capacity(shape.len());
    packed.extend_from_slice(first.as_bytes());
    packed.push(b'\n');

    let mut before = "";
    for line in rest.lines() {
        let pairs = line.bytes().zip(before.bytes());
        let same = pairs.take_while(|(new, old)| new == old).count();
        let same = line.floor_char_boundary(same);

        put_length(&mut packed, same);
        packed.extend_from_slice(&line.as_bytes()[same..]);
        packed.push(b'\n');
        before = line;
    }
    packed
}

pub fn unpack(budget: &Budget, packed: &[u8]) -> Result<String, PakError> {
    let line_of = |packed: &[u8]| packed.iter().position(|&byte| byte == b'\n');
    let first = line_of(packed).map_or(packed.len(), |end| end + 1);
    let (first, mut rest) = packed.split_at(first);

    let first = core::str::from_utf8(first)?;
    if first != format!("format {FORMAT}\n") {
        return Ok(String::from(first));
    }

    // A few bytes can say that a long line is there again, so without a budget a small file fills the memory.
    let _restore = budget.start(memory_budget(packed.len()), 0)?;
    let mut shape = String::with_capacity(packed.len().min(4096).next_power_of_two());
    shape.push_str(first);
    let mut before = shape.len()..shape.len();
    while !rest.is_empty() {
        let same = usize::try_from(read_varint(&mut rest)?).unwrap_or(usize::MAX);
        let end = line_of(rest).ok_or(PakReason::Truncated)?;
        let (new, after) = rest.split_at(end + 1);
        budget.charge(new.len().saturating_add(same).saturating_mul(TEXT_MEMORY))?;

        let Some(same) = shape[before.clone()].get(..same).map(str::len) else {
            return Err(PakError::invalid(
                "a line of the shape shares more than there is",
                Some(same as u64),
            ));
        };
        let start = shape.len();
        shape.extend_from_within(before.start..before.start + same);
        shape.push_str(core::str::from_utf8(new)?);
        before = start..shape.len() - 1;
        rest = after;
    }
    Ok(shape)
}

/// Reads a file from [`save`] or [`save_cache`], also one from before you changed your types.
///
/// `changes` has every field that got its default and everything you lost, make a copy of the file before you save over
/// it.
///
/// # What you can change
///
/// * Put `#[pak(was = "OldName")]` on a field, variant or type with a new name, or pakke thinks you removed the old
///   one. Nested unit and tuple structs need it too, the name is all that distinguishes `Kmh(f32)` from `Mph(f32)`.
/// * You can reorder named fields and variants, remove named fields, widen a `u8` to a `u32` or put a `T` in an
///   `Option<T>`. Only append fields to tuple structs.
/// * A new field needs a `#[pak(default)]`.
/// * Put `#[pak(reset)]` on a field to get its default when the old value doesn't fit, also when it's over a new
///   `max_len`. Without it the file won't load.
/// * Removing a variant only breaks files that use it. With `#[pak(default)]` on the enum they get its default.
///
/// # What stays strict
///
/// * In map keys and set items only new fields can get defaults, and a file where two keys turn into one is refused.
///   Put `reset` on the whole map or set to discard it.
/// * Inside a secret you can only rename with `was`. A value over a limit in there fails even with a `reset` around it.
/// * Your own `impl Encode` is another type when its name or [`VERSION`](crate::Encode::VERSION) changes, so you can
///   only take it out or reset the field.
#[track_caller]
pub fn load<T: Pak + 'static>(file: &[u8]) -> Result<(T, Vec<PakChange>), (PakError, String)> {
    match load_plain(file) {
        Ok(read) => Ok(read),
        Err(error) => Err(error.reported("load", type_name::<T>())),
    }
}

pub fn load_plain<T: Pak + 'static>(file: &[u8]) -> Result<(T, Vec<PakChange>), PakError> {
    let (packed, message) = open(file).map_err(hide_start::<T>)?;
    if let Some(saved) = cached(packed) {
        if saved != sum::<T>() {
            let wanted = last_names(T::name());
            return Err(PakReason::OldCache { wanted }.into());
        }
        return Budget::with(|budget| read_current(budget, message));
    }

    Budget::with(|budget| read_file(budget, packed, message))
}

fn cached(packed: &[u8]) -> Option<u64> {
    let (header, sum) = packed.split_last_chunk()?;
    let header = header.strip_suffix(&[CACHE])?;
    (header == format!("format {FORMAT}\n").as_bytes()).then(|| u64::from_le_bytes(*sum))
}

pub fn has_secret<T: Encode>() -> bool {
    if <T::Bytes as SentBytes>::SECRET {
        return true;
    }

    // A field can also be called `secret`, so this only looks at the type behind it.
    let shape = shape::<T>();
    let mut labels = shape
        .lines()
        .map(|line| line.rsplit(": ").next().unwrap_or(line));
    labels.any(|label| label.split(' ').next() == Some("secret"))
}

/// Somebody can pick the wrong one of their files, and its first bytes could be a secret too.
fn hide_start<T: Encode>(mut error: PakError) -> PakError {
    if let PakReason::NotSaved { start } = &mut error.0.reason
        && has_secret::<T>()
    {
        start.clear();
    }
    error
}

fn open(file: &[u8]) -> Result<(&[u8], &[u8]), PakError> {
    let cut_off = |all| PakReason::CutOff {
        bytes: file.len(),
        all,
    };
    let Some(mut rest) = file.strip_prefix(START) else {
        return Err(match file {
            [] => PakReason::Empty,
            _ if START.starts_with(file) => cut_off(None),
            _ => PakReason::NotSaved {
                start: file.iter().take(8).map(|&byte| char::from(byte)).collect(),
            },
        }
        .into());
    };

    let length = match read_varint(&mut rest) {
        Ok(length) => usize::try_from(length).unwrap_or(usize::MAX),
        Err(error) if matches!(error.reason, PakReason::Truncated) => {
            return Err(cut_off(None).into());
        }
        Err(_) => return Err(PakReason::Broken.into()),
    };
    if rest.len() < length {
        let front = file.len() - rest.len();
        return Err(cut_off(Some(front.saturating_add(length))).into());
    }

    let all = &file[..file.len().saturating_sub(SUM)];
    let mut rest = match rest.split_last_chunk::<SUM>() {
        Some((inside, sum)) if rest.len() == length && crc32(all) == u32::from_le_bytes(*sum) => {
            inside
        }
        _ => return Err(PakReason::Broken.into()),
    };

    let shape = usize::try_from(read_varint(&mut rest)?).unwrap_or(usize::MAX);
    match rest.split_at_checked(shape) {
        Some(both) => Ok(both),
        None => Err(PakReason::Truncated.into()),
    }
}
