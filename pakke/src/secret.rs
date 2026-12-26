use super::{
    Encode, Failed, GetMax, Held, MaxLen, Most, Pak, PakError, PakReason, PakSecretBytes, Parts,
    Piece, Reader, Shape, Sink, Source, Wipe, Within, Writer, allowed, file::has_secret,
    sealed::Sealed,
};
use core::mem;
use zeroize::{Zeroize, Zeroizing};

pub struct Secret<T> {
    value: T,
    zeroize: fn(&mut T),
}
impl<T: Encode> Secret<T> {
    pub fn put<S: Sink>(value: &T, sink: &mut S) -> Result<(), PakError> {
        sink.sized(|writer| {
            writer.mark_secret();

            let start = writer.bytes.len();
            let outer = mem::replace(&mut writer.secret, true);
            let result = value.put_open(writer);
            writer.secret = outer;
            if let Err(error) = result {
                return Err(redacted(error));
            }

            let end = writer.bytes.len();
            if let Some(places) = &mut writer.bytes.places {
                places.ranges.push(start..end);
                places.known += 1;
            }
            Ok(())
        })
    }

    pub fn put_max<S: Sink>(value: &T, sink: &mut S, max: usize) -> Result<(), PakError>
    where
        T: MaxLen,
    {
        allowed(value.max_len_count(), max, T::UNIT)?;
        Self::put(value, sink)
    }
}
impl<T: Pak> Secret<T> {
    pub fn get<'a, S: Source<'a>>(source: &mut S) -> Result<T, Failed> {
        Self::open(
            source,
            Within::ALL,
            |reader| T::get_open(reader),
            |value| value.wipe(true),
        )
    }

    fn open<'a, S: Source<'a>>(
        source: &mut S,
        max: Within,
        get: fn(&mut Reader<'_>) -> Result<T, Failed>,
        wipe: fn(&mut T),
    ) -> Result<T, Failed> {
        let mut inner = source.sized()?;
        let budget = inner.budget;
        budget.saw_message(inner.rest);
        budget.check(max.check(&inner))?;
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
    pub fn get_pieces<'a, P: Piece<Value = T>, S: Source<'a>>(
        source: &mut S,
        max: Within,
    ) -> Result<T, Failed> {
        Self::open(source, max, P::get, |value| P::zero(value, true))
    }

    pub fn get_max<'a, S: Source<'a>>(source: &mut S, max: Within) -> Result<T, Failed> {
        Self::open(source, max, T::get_secret, |value| {
            value.zero();
            value.wipe(true);
        })
    }
}

#[cold]
pub fn redact<T: Encode>(error: PakError) -> PakError {
    match has_secret::<T>() {
        true => redacted(error),
        false => error,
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
        PakReason::NotSaved { start } => start.zeroize(),
        reason @ PakReason::ValueRefused { .. } => {
            *reason = PakReason::ValueRefused {
                error: "there's a secret in it, so what your code said about it isn't shown".into(),
            };
        }
        PakReason::MaxLen { .. }
        | PakReason::TypeChanged { .. }
        | PakReason::UnsaidSecret { .. }
        | PakReason::Broken
        | PakReason::Empty
        | PakReason::CutOff { .. }
        | PakReason::OtherType { .. }
        | PakReason::NoFile { .. }
        | PakReason::File { .. }
        | PakReason::NotFlushed { .. }
        | PakReason::OldCache { .. }
        | PakReason::OtherFormat { .. }
        | PakReason::TooDeep { .. }
        | PakReason::TooMuchMemory { .. }
        | PakReason::Allocation { .. }
        | PakReason::Truncated => {}
    }

    error
}

impl<T: Encode> Encode for Secret<T> {
    type Bytes = PakSecretBytes;

    const SHOWS: bool = false;
    const INLINE: usize = T::INLINE;
    const STACK: usize = T::STACK;
    const HANDWRITTEN: bool = false;
    const BORROWS: bool = T::BORROWS;
    const ALIGN: usize = T::ALIGN;
    const MOST: Most = T::MOST.secret(T::SECRET);

    fn wipe(&mut self, _secret: bool) {
        (self.zeroize)(&mut self.value);
        self.value.wipe(true);
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.secret::<T>();
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        Self::put(&self.value, sink)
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
            value: Self::get_max(source, Within::ALL)?,
            zeroize: T::zero,
        })
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Pak::get_from(reader).map_err(|failed| reader.why(failed))
    }
}

/// The same as a `#[pak(secret)]` on what's in it.
impl<T: Encode + Zeroize> Encode for Zeroizing<T> {
    type Bytes = PakSecretBytes;

    const INLINE: usize = T::INLINE;
    const STACK: usize = T::STACK;
    const MAX_BYTES: usize = match T::SECRET {
        true => T::MAX_BYTES,
        false => Most::number(T::MAX_BYTES).secret(false).bytes,
    };
    const MAX_ITEMS: usize = T::MAX_ITEMS;
    const MOST: Most = T::MOST.secret(T::SECRET);
    const HANDWRITTEN: bool = false;
    const SECRET: bool = true;
    const BORROWS: bool = T::BORROWS;
    const ALIGN: usize = T::ALIGN;
    const WAS: &'static [(usize, usize, &'static str)] = T::WAS;

    fn wipe(&mut self, _secret: bool) {
        (**self).zeroize();
        (**self).wipe(true);
    }

    fn wire_shape(shape: &mut impl Shape) {
        shape.secret::<Self>();
    }

    fn open_shape(shape: &mut impl Shape) {
        T::open_shape(shape);
    }

    #[inline]
    fn put_in<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        Secret::<T>::put(self, sink)
    }

    #[inline]
    fn put_open<S: Sink>(&self, sink: &mut S) -> Result<(), PakError> {
        T::put_open(self, sink)
    }

    fn encode_data(&self, writer: &mut Writer) -> Result<(), PakError> {
        Encode::put_in(self, writer)
    }
}
impl<T: Pak + Zeroize> Pak for Zeroizing<T> {
    fn parts(parts: &mut impl Parts) {
        T::parts(parts);
    }

    #[inline]
    fn get_from<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        Secret::<T>::get_max(source, Within::ALL).map(Self::new)
    }

    #[inline]
    fn get_open<'a, S: Source<'a>>(source: &mut S) -> Result<Self, Failed> {
        T::get_open(source).map(Self::new)
    }

    fn decode_data(reader: &mut Reader<'_>) -> Result<Self, PakError> {
        Pak::get_from(reader).map_err(|failed| reader.why(failed))
    }
}
impl<T: Zeroize> Sealed for Zeroizing<T> {}
impl<T: MaxLen + Zeroize> MaxLen for Zeroizing<T> {
    const UNIT: &'static str = T::UNIT;
    const HELD: Held = Held {
        is_secret: true,
        ..T::HELD
    };

    fn max_len_count(&self) -> usize {
        T::max_len_count(self)
    }

    fn count_in(reader: &mut Reader<'_>) -> Result<usize, PakError> {
        reader.length()?;
        T::count_open(reader)
    }

    fn count_open(reader: &mut Reader<'_>) -> Result<usize, PakError> {
        T::count_open(reader)
    }
}
impl<T: Pak + MaxLen + Zeroize> GetMax for Zeroizing<T> {
    #[inline]
    fn get_max<'a, S: Source<'a>>(source: &mut S, max: usize) -> Result<Self, Failed> {
        Secret::<T>::get_max(source, Within::of::<T>(max)).map(Self::new)
    }
}
