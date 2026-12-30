use platform_utils::time::{Duration, SystemTime, SystemTimeError, UNIX_EPOCH};
use prost_types::Timestamp;

pub(crate) fn web_time_to_prost_timestamp(
    system_time: &SystemTime,
) -> Result<Timestamp, SystemTimeError> {
    let duration = system_time.duration_since(UNIX_EPOCH)?;
    Ok(Timestamp {
        seconds: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        nanos: i32::try_from(duration.subsec_nanos()).unwrap_or_default(),
    })
}

/// Bounds of `google.protobuf.Timestamp`: up to 9999-12-31T23:59:59.999999999Z.
const MAX_TIMESTAMP_SECS: u64 = 253_402_300_799;
const NANOS_PER_SEC: u64 = 1_000_000_000;

pub(crate) fn prost_timestamp_to_web_time(timestamp: &Timestamp) -> Option<SystemTime> {
    let seconds = prost_timestamp_to_secs(timestamp)?;
    let nanos = u64::try_from(timestamp.nanos)
        .ok()
        .filter(|n| *n < NANOS_PER_SEC)?;
    UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))?
        .checked_add(Duration::from_nanos(nanos))
}

pub(crate) fn prost_timestamp_to_secs(timestamp: &Timestamp) -> Option<u64> {
    let seconds = u64::try_from(timestamp.seconds).ok()?;
    (seconds <= MAX_TIMESTAMP_SECS).then_some(seconds)
}

#[cfg(test)]
mod tests;
