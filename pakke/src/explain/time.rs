use crate::PakError;
#[cfg(feature = "jiff")]
use jiff::{
    SignedDuration, Timestamp,
    civil::{Date, Time},
};
use std::{
    any::type_name,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub fn tracked(ty: &str) -> bool {
    [
        type_name::<Duration>(),
        type_name::<SystemTime>(),
        #[cfg(feature = "jiff")]
        type_name::<SignedDuration>(),
        #[cfg(feature = "jiff")]
        type_name::<Timestamp>(),
        #[cfg(feature = "jiff")]
        type_name::<Date>(),
        #[cfg(feature = "jiff")]
        type_name::<Time>(),
    ]
    .contains(&ty)
}

pub fn validate(ty: &str, values: &[i128]) -> Result<(), PakError> {
    match *values {
        [_, 0..=999_999_999] if ty == type_name::<Duration>() => {}
        [_, _] if ty == type_name::<Duration>() => {
            return Err(PakError::new("nanoseconds must be less than a second"));
        }
        [before, seconds, nanos @ 0..=999_999_999] if ty == type_name::<SystemTime>() => {
            let offset = Duration::new(seconds as u64, nanos as u32);
            let time = if before != 0 {
                UNIX_EPOCH.checked_sub(offset)
            } else {
                UNIX_EPOCH.checked_add(offset)
            };

            time.ok_or_else(|| PakError::new("time is out of range"))?;
        }
        #[cfg(feature = "jiff")]
        [seconds, nanos]
            if ty == type_name::<SignedDuration>() || ty == type_name::<Timestamp>() =>
        {
            if nanos.unsigned_abs() >= 1_000_000_000 {
                return Err(PakError::new("nanoseconds must be less than a second"));
            }

            if seconds < 0 && nanos > 0 || seconds > 0 && nanos < 0 {
                return Err(PakError::new("seconds and nanoseconds have opposite signs"));
            }

            if ty == type_name::<Timestamp>() {
                let offset = SignedDuration::new(seconds as i64, nanos as i32);
                Timestamp::from_duration(offset).map_err(PakError::new)?;
            }
        }
        #[cfg(feature = "jiff")]
        [year, month, day] if ty == type_name::<Date>() => {
            Date::new(year as i16, month as i8, day as i8).map_err(PakError::new)?;
        }
        #[cfg(feature = "jiff")]
        [hour, minute, second, nanos] if ty == type_name::<Time>() => {
            Time::new(hour as i8, minute as i8, second as i8, nanos as i32)
                .map_err(PakError::new)?;
        }
        _ => return Err(PakError::new("invalid time fields")),
    }

    Ok(())
}
