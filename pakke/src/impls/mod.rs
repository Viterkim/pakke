macro_rules! through {
    (encode) => {
        const HANDWRITTEN: bool = false;

        #[inline]
        fn encode_data(&self, writer: &mut $crate::Writer) -> Result<(), $crate::PakError> {
            self.put_in(writer)
        }
    };
    (decode) => {
        #[inline]
        fn decode_data(reader: &mut $crate::Reader<'_>) -> Result<Self, $crate::PakError> {
            Self::get_from(reader).map_err(|failed| reader.why(failed))
        }
    };
}

macro_rules! together {
    ($bytes:ty) => {
        $bytes
    };
    ($bytes:ty, $($more:ty),+) => {
        <$bytes as $crate::SentBytes>::And<together!($($more),+)>
    };
}

mod boxes;
#[macro_use]
mod fields;
#[cfg(feature = "jiff")]
mod jiff;
mod lists;
mod maps;
mod numbers;
mod options;
mod refs;
mod text;

pub use lists::{array, wrong_length};
