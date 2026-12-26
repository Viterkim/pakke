use crate::{
    Encode,
    shape::{MAX_ITEMS, MAX_LEN, shape},
};

pub fn sum<T: Encode>() -> u64 {
    let shape = shape::<T>();
    let lines = shape.lines().map(|line| {
        let line = line.split(MAX_LEN).next().unwrap_or(line);
        line.split(MAX_ITEMS).next().unwrap_or(line)
    });

    lines.fold(0, |sum, line| {
        let bytes = line.bytes().fold(sum, |sum, byte| mix(sum, byte.into()));
        mix(bytes, u64::from(b'\n'))
    })
}

/// This ends up in files, so it can't change and it can't be std's hasher.
fn mix(sum: u64, value: u64) -> u64 {
    let mixed = (sum.rotate_left(23) ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mixed = (mixed ^ mixed >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93);
    mixed ^ mixed >> 32
}
