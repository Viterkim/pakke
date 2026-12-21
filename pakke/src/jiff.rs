use super::{Layout, Pack, Pak, PakError, Reader, Shape, Survey, Unpack, Writer, aggregate_size};
use jiff::{
    SignedDuration, Timestamp,
    civil::{Date, DateTime, Time},
};

impl Pak for Timestamp {
    fields!(Timestamp, |value| {
        since_epoch: SignedDuration = &value.as_duration(),
    } => Self::from_duration(since_epoch).map_err(PakError::new));
}

impl Pak for SignedDuration {
    fields!(SignedDuration, |value| {
        seconds: i64 = &value.as_secs(),
        nanos: i32 = &value.subsec_nanos(),
    } => signed_duration(seconds, nanos));
}

fn signed_duration(seconds: i64, nanos: i32) -> Result<SignedDuration, PakError> {
    if nanos.unsigned_abs() >= 1_000_000_000 {
        return Err(PakError::new("nanoseconds must be less than a second"));
    }

    if seconds < 0 && nanos > 0 || seconds > 0 && nanos < 0 {
        return Err(PakError::new("seconds and nanoseconds have opposite signs"));
    }

    Ok(SignedDuration::new(seconds, nanos))
}

impl Pak for Date {
    fields!(Date, |value| {
        year: i16 = &value.year(),
        month: i8 = &value.month(),
        day: i8 = &value.day(),
    } => Self::new(year, month, day).map_err(PakError::new));
}

impl Pak for Time {
    fields!(Time, |value| {
        hour: i8 = &value.hour(),
        minute: i8 = &value.minute(),
        second: i8 = &value.second(),
        nanos: i32 = &value.subsec_nanosecond(),
    } => Self::new(hour, minute, second, nanos).map_err(PakError::new));
}

impl Pak for DateTime {
    fields!(DateTime, |value| {
        date: Date = &value.date(),
        time: Time = &value.time(),
    } => Ok(Self::from_parts(date, time)));
}
