use crate::encode::{has_nested_secret, propagate_secret};
use alloc::{string::String, vec::Vec};
use core::{
    fmt::{Result as FmtResult, Write},
    mem,
    ops::{Deref, DerefMut, Range},
};
use zeroize::Zeroize;

pub fn wipe(bytes: &mut [u8]) {
    let (start, words, end) = bytemuck::pod_align_to_mut::<u8, u128>(bytes);
    start.zeroize();
    words.zeroize();
    end.zeroize();
}

// Spare capacity can still contain a previous message.
pub fn wipe_all(bytes: &mut Vec<u8>) {
    bytes.resize(bytes.capacity(), 0);
    wipe(bytes);
    bytes.clear();
}

#[derive(Default)]
pub struct Places {
    pub ranges: Vec<Range<usize>>,
    pub known: usize,
}

#[derive(Clone, Copy, Default)]
pub struct Marks {
    pub secrets: usize,
    pub ranges: usize,
    pub known: usize,
}

#[derive(Default)]
pub struct Buffer {
    bytes: Vec<u8>,
    secrets: usize,
    pub places: Option<Places>,
    // `encode_into` can start with secrets already in the buffer.
    reused: bool,
    // The encoder can mark a secret after truncation, so remember how many bytes to wipe.
    truncated_end: usize,
    pub outer_secret: bool,
}
impl Buffer {
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        let mut buffer = Self::default();
        buffer.bytes = Vec::with_capacity(capacity);
        buffer
    }

    /// Use `reused` if the Vec ever held secrets. Growing the buffer can copy bytes without wiping the original.
    pub fn after(bytes: Vec<u8>) -> Self {
        let mut buffer = Self::default();
        buffer.bytes = bytes;
        buffer
    }

    pub fn reused(bytes: Vec<u8>) -> Self {
        let mut buffer = Self::after(bytes);
        buffer.reused = true;
        buffer
    }

    pub fn mark_secret(&mut self) {
        self.secrets += 1;
        self.wipe_truncated();
    }

    pub fn marks(&self) -> Marks {
        let mut marks = Marks {
            secrets: self.secrets,
            ..Marks::default()
        };
        if let Some(places) = &self.places {
            marks.ranges = places.ranges.len();
            marks.known = places.known;
        }
        marks
    }

    pub fn restore_marks(&mut self, marks: Marks) {
        self.secrets = marks.secrets;
        if let Some(places) = &mut self.places {
            places.ranges.truncate(marks.ranges);
            places.known = marks.known;
        }
    }

    pub fn append_secret_ranges(&mut self, from: &Self) {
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

    pub fn cut(&mut self, start: usize, end: usize, before: &Marks, after: &Marks) {
        let length = self.len();
        self.bytes.copy_within(end.., start);
        self.truncate(length - (end - start));

        self.secrets -= after.secrets - before.secrets;
        if let Some(places) = &mut self.places {
            places.known -= after.known - before.known;
            places.ranges.drain(before.ranges..after.ranges);
            for range in &mut places.ranges[before.ranges..] {
                *range = range.start - (end - start)..range.end - (end - start);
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
        if self.secrets == 0 && !self.reused && !has_nested_secret() {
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

        wipe_all(&mut self.bytes);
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
        self.truncated_end = self.truncated_end.max(self.len());
        self.bytes.truncate(length);

        if self.secrets > 0 {
            self.wipe_truncated();
        }
    }

    fn wipe_truncated(&mut self) {
        let count = self.truncated_end.saturating_sub(self.len());
        self.bytes.spare_capacity_mut()[..count].zeroize();
        self.truncated_end = 0;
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
        if propagate_secret(self.outer_secret) || self.secrets > 0 {
            wipe_all(&mut self.bytes);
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
