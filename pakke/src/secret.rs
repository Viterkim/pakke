use super::{
    Encode, Failed, Pak, PakError, PakReason, Parts, Piece, Reader, Shape, Sink, Source, Wipe,
    Writer, allowed, length_of,
};
use core::mem;
use zeroize::Zeroize;

pub struct Secret<T> {
    value: T,
    zeroize: fn(&mut T),
}
impl<T: Encode> Secret<T> {
    pub fn put<S: Sink>(value: &T, sink: &mut S, max: usize) -> Result<(), PakError> {
        let writer = sink.stream()?;
        writer.mark_secret();

        let start = writer.bytes.len();
        writer.length(0);
        let outer = mem::replace(&mut writer.secret, true);
        let result = value.put_open(writer);
        writer.secret = outer;
        if let Err(error) = result {
            return Err(redacted(error));
        }

        let end = writer.bytes.len();
        let len = end - start - 1;
        allowed(len, max, "bytes")?;

        let width = length_of(len as u64);
        if width > 1 {
            writer.bytes.resize(end + width - 1, 0);
            writer.bytes.copy_within(start + 1..end, start + width);
        }

        let mut remaining = len;
        for byte in &mut writer.bytes[start..start + width] {
            *byte = remaining as u8 | if remaining >= 128 { 128 } else { 0 };
            remaining >>= 7;
        }
        if let Some(places) = &mut writer.bytes.places {
            places.ranges.push(start + width..start + width + len);
            places.known += 1;
        }
        Ok(())
    }
}
impl<T: Pak> Secret<T> {
    /// For a type that's a secret itself.
    pub fn get<'a, S: Source<'a>>(source: &mut S) -> Result<T, Failed> {
        Self::open(
            source,
            usize::MAX,
            |reader| T::get_open(reader),
            |value| value.wipe(true),
        )
    }

    fn open<'a, S: Source<'a>>(
        source: &mut S,
        max: usize,
        get: fn(&mut Reader<'_>) -> Result<T, Failed>,
        wipe: fn(&mut T),
    ) -> Result<T, Failed> {
        let reader = source.stream()?;
        let budget = reader.budget;
        let len = budget.check(reader.length())?;
        if budget.watched.get() {
            let start = reader.rest.as_ptr() as usize;
            budget.saw_secret(start..start + len.min(reader.rest.len()));
        }

        budget.check(budget.within(len, max, "bytes"))?;
        let bytes = budget.check(reader.take(len))?;
        let mut inner = reader.inside(bytes, reader.depth);
        inner.secret = true;

        let mut value = match get(&mut inner) {
            Ok(value) => value,
            Err(failed) => return Err(budget.fail(redacted(budget.why(failed)))),
        };
        if let Err(error) = inner.end() {
            wipe(&mut value);
            return Err(budget.fail(error));
        }

        Ok(value)
    }
}
impl<T: Pak + Wipe> Secret<T> {
    /// The same when we know what it's made of.
    pub fn get_pieces<'a, P: Piece<Value = T>, S: Source<'a>>(
        source: &mut S,
        max: usize,
    ) -> Result<T, Failed> {
        let get = |reader: &mut Reader<'_>| P::get(reader, usize::MAX);
        Self::open(source, max, get, |value| P::zero(value, true))
    }

    pub fn get_max<'a, S: Source<'a>>(source: &mut S, max: usize) -> Result<T, Failed> {
        Self::open(source, max, T::get_secret, |value| {
            value.zero();
            value.wipe(true);
        })
    }
}

// Reports end up in logs, and an error from in here can have the secret in its text.
#[cold]
fn redacted(mut error: PakError) -> PakError {
    if let Some(mut report) = error.0.report.take() {
        report.0.zeroize();
    }

    match &mut error.0.reason {
        PakReason::Invalid { got, .. } => *got = None,
        reason @ PakReason::Refused { .. } => {
            *reason = PakReason::Invalid {
                msg: "a type in the secret said no, its error isn't shown",
                got: None,
            };
        }
        PakReason::MaxLen { .. }
        | PakReason::TooDeep { .. }
        | PakReason::TooMuchMemory { .. }
        | PakReason::Allocation { .. }
        | PakReason::Truncated => {}
    }

    error
}

impl<T: Encode> Encode for Secret<T> {
    const INLINE: usize = T::INLINE;
    const STACK: usize = T::STACK;
    const HANDWRITTEN: bool = false;
    const BORROWS: bool = T::BORROWS;
    const ALIGN: usize = T::ALIGN;

    fn wipe(&mut self, _secret: bool) {
        (self.zeroize)(&mut self.value);
        self.value.wipe(true);
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.secret::<T>();
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        Self::put(&self.value, sink, usize::MAX)
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        Encode::put_in(self, writer)
    }
}
impl<T: Pak + Wipe> Pak for Secret<T> {
    fn parts(parts: &mut impl Parts) {
        parts.part::<T>();
    }

    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        Ok(Self {
            value: Self::get_max(source, usize::MAX)?,
            zeroize: T::zero,
        })
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Pak::get_from(reader).map_err(|failed| reader.why(failed))
    }
}
