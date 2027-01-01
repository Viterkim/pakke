use crate::{
    Encode, Failed, Fill, Guard, Kind, Most, Number, Pak, PakError, Reader, Shape, Sink, Slots,
    Source, Walk, Writer, slot,
    table::{BLOCK, inside::ROUND, read, write},
};
use alloc::vec::Vec;

/// A signed count of steps, with `PER` steps per unit. `PakFixed<100>` represents hundredths.
///
/// Put `#[pak(as = PakFixed<100>)]` on an `f32` or `f64` field to send 1.256 as 126 steps
/// and read it back as 1.26. For a list use `#[pak(as = Vec<PakFixed<100>>)]`.
/// Plain float columns keep every bit, even when packed as integers.
///
/// Float conversions require `PER > 0`. Ties round to the even step. NaN, infinity and
/// magnitudes above `2^50 / PER` fail on encode. Raw `steps` can use the full `i64` range.
/// Changing `PER` changes the [`shape`](crate::shape()).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PakFixed<const PER: u32> {
    pub steps: i64,
}
impl<const PER: u32> PakFixed<PER> {
    const SCALE: f64 = {
        assert!(PER > 0, "PakFixed needs at least 1 step per whole number");
        PER as f64
    };
}
#[cfg(feature = "zeroize")]
impl<const PER: u32> zeroize::DefaultIsZeroes for PakFixed<PER> {}
impl<const PER: u32> TryFrom<f64> for PakFixed<PER> {
    type Error = PakError;

    fn try_from(value: f64) -> Result<Self, PakError> {
        let steps = value * Self::SCALE;
        if steps.is_nan() || steps.abs() > MAX_STEPS {
            return Err(PakError::new(
                "NaN, infinity or a float too large for PakFixed",
            ));
        }
        let steps = (steps + ROUND).to_bits().wrapping_sub(ROUND.to_bits());
        Ok(Self {
            steps: steps as i64,
        })
    }
}
impl<const PER: u32> TryFrom<f32> for PakFixed<PER> {
    type Error = PakError;

    fn try_from(value: f32) -> Result<Self, PakError> {
        f64::from(value).try_into()
    }
}
impl<const PER: u32> From<PakFixed<PER>> for f64 {
    fn from(fixed: PakFixed<PER>) -> Self {
        fixed.steps as Self / PakFixed::<PER>::SCALE
    }
}
impl<const PER: u32> From<PakFixed<PER>> for f32 {
    fn from(fixed: PakFixed<PER>) -> Self {
        f64::from(fixed) as Self
    }
}

const MAX_STEPS: f64 = (1_u64 << 50) as f64;

impl<const PER: u32> Encode for PakFixed<PER> {
    type Bytes = Vec<u8>;

    leaf!("PakFixed<{PER}>");
    number!(encode size 8);
}
impl<const PER: u32> Pak for PakFixed<PER> {
    number!(decode);
}
impl<const PER: u32> Number for PakFixed<PER> {
    type Lane = u64;

    const KIND: Kind = {
        let _ = Self::SCALE;
        Kind::signed(8)
    };
    const ZERO: Self = Self { steps: 0 };

    #[cfg_attr(fast, inline(always))]
    fn lane(self) -> u64 {
        self.steps as u64
    }

    #[cfg_attr(fast, inline(always))]
    fn of_lane(lane: u64) -> Option<Self> {
        Some(Self { steps: lane as i64 })
    }

    #[cfg_attr(fast, inline(always))]
    fn write(self, writer: &mut Writer) {
        writer.signed(self.steps);
    }

    #[cfg_attr(fast, inline(always))]
    fn read(reader: &mut Reader<'_>) -> Result<Self, Failed> {
        let steps = reader.budget.check(reader.signed())?;
        Ok(Self { steps })
    }
}
