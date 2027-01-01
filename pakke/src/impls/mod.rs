macro_rules! encode_data {
    () => {
        const HANDWRITTEN: bool = false;

        #[inline]
        fn encode_data(&self, writer: &mut $crate::Writer) -> Result<(), $crate::PakError> {
            self.put_in(writer)
        }
    };
}

macro_rules! decode_data {
    () => {
        #[inline]
        fn decode_data(reader: &mut $crate::Reader<'_>) -> Result<Self, $crate::PakError> {
            Self::get_from(reader).map_err(|failed| reader.why(failed))
        }
    };
}

macro_rules! sent_bytes {
    ($bytes:ty) => {
        $bytes
    };
    ($bytes:ty, $($more:ty),+) => {
        <$bytes as $crate::SentBytes>::And<sent_bytes!($($more),+)>
    };
}

mod boxes;
#[macro_use]
mod fields;
#[macro_use]
mod numbers;
mod fixed;
#[cfg(feature = "jiff")]
mod jiff;
mod lists;
mod maps;
mod options;
mod pak_bytes;
mod refs;
mod text;

pub use fixed::PakFixed;
pub use lists::{array, wrong_length};
pub use pak_bytes::PakBytes;
