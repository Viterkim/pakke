use crate::encode::{gives_up_secret, has_found_secret};
use alloc::{string::String, vec::Vec};
use core::{
    fmt::{Result as FmtResult, Write},
    mem,
    ops::{Deref, DerefMut, Range},
};
use zeroize::Zeroize;

#[derive(Default)]
pub struct Places {
    pub ranges: Vec<Range<usize>>,
    /// How many of the secrets these are. One in a message that somebody made by hand isn't in here.
    pub known: usize,
}

#[derive(Default)]
pub struct Buffer {
    bytes: Vec<u8>,
    /// How many secrets went in here. After the first one all of it gets wiped.
    pub secrets: usize,
    /// Where those are, when `explain` asks.
    pub places: Option<Places>,
    /// It came with somebody else's bytes in it, and those can be a secret too.
    lent: bool,
    /// How far the bytes went before some got cut off. Those have to go too when it's a secret after all.
    cut: usize,
    /// The type around this message already had a secret from another one.
    pub found: bool,
}
impl Buffer {
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        let mut buffer = Self::default();
        buffer.bytes = Vec::with_capacity(capacity);
        buffer
    }

    pub fn lent(bytes: Vec<u8>) -> Self {
        let mut buffer = Self::default();
        buffer.bytes = bytes;
        buffer.lent = true;
        buffer
    }

    pub fn mark_secret(&mut self) {
        self.secrets += 1;
        self.wipe_cut();
    }

    /// These bytes just went in at the end.
    pub fn place_all(&mut self, from: &Self) {
        let start = self.len() - from.len();
        if let Some(places) = &mut self.places
            && from.is_secret()
        {
            places.known += 1;
            match &from.places {
                Some(inside) if inside.known == from.secrets => {
                    let ranges = inside.ranges.iter();
                    let ranges = ranges.map(|range| start + range.start..start + range.end);
                    places.ranges.extend(ranges);
                }
                Some(_) | None => places.ranges.push(start..start + from.len()),
            }
        }
    }

    #[inline]
    pub fn into_vec(mut self) -> Vec<u8> {
        let bytes = mem::take(&mut self.bytes);
        self.places = None;
        mem::forget(self);
        bytes
    }

    pub fn capacity(&self) -> usize {
        self.bytes.capacity()
    }

    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        if additional > self.capacity() - self.len() {
            self.grow(additional);
        }
    }

    #[cold]
    fn grow(&mut self, additional: usize) {
        if self.secrets == 0 && !self.lent && !has_found_secret() {
            self.bytes.reserve(additional);
            return;
        }

        let capacity = self
            .len()
            .saturating_add(additional)
            .max(self.capacity().saturating_mul(2))
            .max(8);
        let mut next = Vec::with_capacity(capacity);
        next.extend_from_slice(&self.bytes);

        self.bytes.zeroize();
        self.bytes = next;
    }

    #[inline]
    pub fn push(&mut self, byte: u8) {
        self.reserve(1);
        self.bytes.push(byte);
    }

    #[inline]
    pub fn extend_from_slice(&mut self, bytes: &[u8]) {
        self.reserve(bytes.len());
        self.bytes.extend_from_slice(bytes);
    }

    pub fn resize(&mut self, length: usize, byte: u8) {
        self.truncate(length);
        self.reserve(length.saturating_sub(self.len()));
        self.bytes.resize(length, byte);
    }

    pub fn truncate(&mut self, length: usize) {
        self.cut = self.cut.max(self.len());
        self.bytes.truncate(length);

        if self.secrets > 0 {
            self.wipe_cut();
        }
    }

    fn wipe_cut(&mut self) {
        let cut = self.cut.saturating_sub(self.len());
        self.bytes.spare_capacity_mut()[..cut].zeroize();
        self.cut = 0;
    }

    pub fn is_secret(&self) -> bool {
        self.secrets > 0
    }
}
impl Deref for Buffer {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}
impl DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        // Nobody took them, so somebody's code failed or panicked.
        if gives_up_secret(self.found) || self.secrets > 0 {
            self.bytes.zeroize();
        }
    }
}

#[derive(Default)]
pub struct Text(pub String);
impl Write for Text {
    fn write_str(&mut self, part: &str) -> FmtResult {
        let len = self.0.len() + part.len();
        if len > self.0.capacity() {
            let mut next = String::with_capacity(len.max(self.0.capacity().saturating_mul(2)));
            next.push_str(&self.0);

            self.0.zeroize();
            self.0 = next;
        }

        self.0.push_str(part);
        Ok(())
    }
}
impl Drop for Text {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
