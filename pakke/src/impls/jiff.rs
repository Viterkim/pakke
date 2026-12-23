use crate::PakError;
use jiff::{
    SignedDuration, Timestamp,
    civil::{Date, DateTime, Time},
};

fields!("jiff::Timestamp", Timestamp, |value| {
    since_epoch: SignedDuration = &value.as_duration(),
} => Self::from_duration(since_epoch).map_err(PakError::new));

fields!("jiff::SignedDuration", SignedDuration, |value| {
    seconds: i64 = &value.as_secs(),
    nanos: i32 = &value.subsec_nanos(),
} => signed_duration(seconds, nanos));

fn signed_duration(seconds: i64, nanos: i32) -> Result<SignedDuration, PakError> {
    if nanos.unsigned_abs() >= 1_000_000_000 {
        return Err(PakError::invalid(
            "nanoseconds must be less than a second",
            Some(nanos.unsigned_abs().into()),
        ));
    }

    if seconds < 0 && nanos > 0 || seconds > 0 && nanos < 0 {
        return Err(PakError::invalid(
            "seconds and nanoseconds have opposite signs",
            None,
        ));
    }

    Ok(SignedDuration::new(seconds, nanos))
}

fields!("jiff::Date", Date, |value| {
    year: i16 = &value.year(),
    month: i8 = &value.month(),
    day: i8 = &value.day(),
} => Self::new(year, month, day).map_err(PakError::new));

fields!("jiff::Time", Time, |value| {
    hour: i8 = &value.hour(),
    minute: i8 = &value.minute(),
    second: i8 = &value.second(),
    nanos: i32 = &value.subsec_nanosecond(),
} => Self::new(hour, minute, second, nanos).map_err(PakError::new));

fields!("jiff::DateTime", DateTime, |value| {
    date: Date = &value.date(),
    time: Time = &value.time(),
} => Ok(Self::from_parts(date, time)));
