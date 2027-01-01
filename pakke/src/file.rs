use super::{
    Encode, Pak, PakChange, PakError, PakReason, SentBytes,
    cache::sum,
    crc::crc32,
    decode::read_varint,
    encode::encode_after,
    memory_budget,
    old_shape::{read_current, read_file},
    shape,
    shape::{FORMAT, last_names},
    types::Budget,
};
use alloc::{format, string::String, vec::Vec};
use core::any::type_name;

pub const START: &[u8] = b"\xffpak";

pub const SUM: usize = 4;

const MAX_LENGTH: usize = 10;

const CACHE: u8 = 0xff;

const TEXT_MEMORY: usize = 16;

/// Encodes a value with its [`shape`](crate::shape()) so [`load`] can read the file after you change the type.
/// In a table, store one shape for all the rows and read them with [`old_shape`](crate::old_shape()).
#[track_caller]
pub fn save<T: Encode>(value: &T) -> Result<T::Bytes, (PakError, String)> {
    match save_plain(value) {
        Ok(file) => Ok(file),
        Err(error) => Err(error.reported("save", type_name::<T>())),
    }
}

pub fn save_plain<T: Encode>(value: &T) -> Result<T::Bytes, PakError> {
    encode_file(value, &pack(&shape::<T>()))
}

/// Like [`save`] with 18 bytes in place of the [`shape`](crate::shape()). Only for data you can recreate.
///
/// A rename invalidates the cache, including one marked `was`. Rebuild it when [`load`] returns
/// [`PakReason::OldCache`]. You can change limits if the data fits.
#[track_caller]
pub fn save_cache<T: Encode>(value: &T) -> Result<T::Bytes, (PakError, String)> {
    let mut header = format!("format {FORMAT}\n").into_bytes();
    header.push(CACHE);
    header.extend_from_slice(&sum::<T>().to_le_bytes());

    match encode_file(value, &header) {
        Ok(file) => Ok(file),
        Err(error) => Err(error.reported("save_cache", type_name::<T>())),
    }
}

fn encode_file<T: Encode>(value: &T, shape: &[u8]) -> Result<T::Bytes, PakError> {
    let body = START.len() + MAX_LENGTH + SUM;
    let mut file = Vec::with_capacity(body + MAX_LENGTH + shape.len());
    file.resize(body, 0);
    put_length(&mut file, shape.len());
    file.extend_from_slice(shape);

    let mut saved = encode_after(file, value)?;
    let file = saved.as_vec();

    let mut start = START.to_vec();
    put_length(&mut start, file.len() - body + SUM);
    file[..start.len()].copy_from_slice(&start);
    file.copy_within(body.., start.len());
    file.truncate(file.len() - body + start.len());

    let sum = crc32(file);
    file.extend_from_slice(&sum.to_le_bytes());
    Ok(saved)
}

fn put_length(file: &mut Vec<u8>, mut length: usize) {
    while length >= 0x80 {
        file.push(length as u8 | 0x80);
        length >>= 7;
    }
    file.push(length as u8);
}

fn pack(shape: &str) -> Vec<u8> {
    let (first, rest) = shape.split_once('\n').unwrap_or((shape, ""));
    let mut packed = Vec::with_capacity(shape.len());
    packed.extend_from_slice(first.as_bytes());
    packed.push(b'\n');

    let mut previous = "";
    for line in rest.lines() {
        let pairs = line.bytes().zip(previous.bytes());
        let shared = pairs.take_while(|(new, old)| new == old).count();
        let shared = line.floor_char_boundary(shared);

        put_length(&mut packed, shared);
        packed.extend_from_slice(&line.as_bytes()[shared..]);
        packed.push(b'\n');
        previous = line;
    }
    packed
}

pub fn unpack(budget: &Budget, packed: &[u8]) -> Result<String, PakError> {
    let newline = |packed: &[u8]| packed.iter().position(|&byte| byte == b'\n');
    let first = newline(packed).map_or(packed.len(), |end| end + 1);
    let (first, mut rest) = packed.split_at(first);

    let first = core::str::from_utf8(first)?;
    if first != format!("format {FORMAT}\n") {
        return Ok(String::from(first));
    }

    // A few bytes can repeat the entire previous line.
    let _restore = budget.start(memory_budget(packed.len()), 0)?;
    let mut shape = String::with_capacity(packed.len().min(4096).next_power_of_two());
    shape.push_str(first);
    let mut previous = shape.len()..shape.len();
    while !rest.is_empty() {
        let shared = usize::try_from(read_varint(&mut rest)?).unwrap_or(usize::MAX);
        let end = newline(rest).ok_or(PakReason::Truncated)?;
        let (new, after) = rest.split_at(end + 1);
        budget.charge(new.len().saturating_add(shared).saturating_mul(TEXT_MEMORY))?;

        if shape[previous.clone()].get(..shared).is_none() {
            return Err(PakError::invalid(
                "invalid prefix length for the previous line of the shape",
                Some(shared as u64),
            ));
        }

        let start = shape.len();
        shape.extend_from_within(previous.start..previous.start + shared);
        shape.push_str(core::str::from_utf8(new)?);
        previous = start..shape.len() - 1;
        rest = after;
    }
    Ok(shape)
}

/// Reads a value from [`save`] or [`save_cache`] and reports [changes](PakChange).
/// Back up the file before saving over it or you'll lose any fields we skipped or reset.
///
/// # What you can change after [`save`]
///
/// * Reorder named fields and variants, remove named fields, widen a `u8` to a `u32` or wrap a `T` in an
///   `Option<T>`. Only append fields to tuple structs.
/// * Put `#[pak(was = "OldName")]` on renamed fields, variants and types. Don't forget nested unit and
///   tuple structs. Only the name distinguishes `Kmh(f32)` from `Mph(f32)`.
/// * Give new fields a `#[pak(default)]`. For an existing field whose value no longer fits, e.g. after
///   lowering `max_len`, use `#[pak(reset)]` or the file won't load.
/// * Put `#[pak(default)]` on the enum to read removed variants as the default. Otherwise a file
///   that uses a removed variant won't load.
///
/// # What stays strict
///
/// * In map keys and set items only new fields can get defaults. Put `reset` on the whole map or set
///   to discard it when a key no longer fits. If removing a field makes two keys identical,
///   [`load`] fails even with `reset`.
/// * Inside a secret you can only rename with `was` and change limits. Put `reset` on the whole secret.
/// * Changing the name or [`VERSION`](crate::Encode::VERSION) of your own `impl Encode` makes it a different
///   type. You can remove or reset the field.
#[track_caller]
pub fn load<T: Pak + 'static>(file: &[u8]) -> Result<(T, Vec<PakChange>), (PakError, String)> {
    match load_plain(file) {
        Ok(read) => Ok(read),
        Err(error) => Err(error.reported("load", type_name::<T>())),
    }
}

pub fn load_plain<T: Pak + 'static>(file: &[u8]) -> Result<(T, Vec<PakChange>), PakError> {
    let (packed, message) = open(file).map_err(hide_start::<T>)?;
    if let Some(saved) = cache_sum(packed) {
        if saved != sum::<T>() {
            let wanted = last_names(T::name());
            return Err(PakReason::OldCache { wanted }.into());
        }
        return Budget::with(|budget| read_current(budget, message));
    }

    Budget::with(|budget| read_file(budget, packed, message))
}

fn cache_sum(packed: &[u8]) -> Option<u64> {
    let (header, sum) = packed.split_last_chunk()?;
    let header = header.strip_suffix(&[CACHE])?;
    (header == format!("format {FORMAT}\n").as_bytes()).then(|| u64::from_le_bytes(*sum))
}

pub fn has_secret<T: Encode>() -> bool {
    if <T::Bytes as SentBytes>::SECRET {
        return true;
    }

    let shape = shape::<T>();
    let mut labels = shape
        .lines()
        .map(|line| line.rsplit(": ").next().unwrap_or(line));
    labels.any(|label| label.split(' ').next() == Some("secret"))
}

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
        let header = file.len() - rest.len();
        return Err(cut_off(Some(header.saturating_add(length))).into());
    }

    let Some((mut payload, sum)) = rest.split_last_chunk::<SUM>() else {
        return Err(PakReason::Broken.into());
    };
    if rest.len() != length || crc32(&file[..file.len() - SUM]) != u32::from_le_bytes(*sum) {
        return Err(PakReason::Broken.into());
    }

    let shape_len = usize::try_from(read_varint(&mut payload)?).unwrap_or(usize::MAX);
    payload
        .split_at_checked(shape_len)
        .ok_or_else(|| PakReason::Truncated.into())
}
