//! UTC formatting without a chrono dependency: the readable timestamps the
//! environment block and rollout records carry, and the compact id form a
//! session file is named after.

use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// UTC calendar date for a unix timestamp, `YYYY-MM-DD`.
pub fn utc_date(unix_secs: u64) -> String {
    let (y, m, d) = civil_from_days((unix_secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// UTC timestamp for a unix time, `YYYY-MM-DDTHH:MM:SSZ` — the readable form
/// for a record a human may open, next to the millisecond `ts` the rollout log
/// uses for a record only kloop reads.
pub fn utc_timestamp(unix_secs: u64) -> String {
    let date = utc_date(unix_secs);
    let (hours, minutes, seconds) = time_of_day(unix_secs);
    format!("{date}T{hours:02}:{minutes:02}:{seconds:02}Z")
}

/// Now, as [`utc_timestamp`].
pub fn utc_now_timestamp() -> String {
    utc_timestamp(now_secs())
}

pub fn utc_today() -> String {
    utc_date(now_secs())
}

pub(crate) fn timestamp_id(unix_secs: u64) -> String {
    let (y, m, d) = civil_from_days((unix_secs / 86_400) as i64);
    let (hours, minutes, seconds) = time_of_day(unix_secs);
    format!("{y:04}{m:02}{d:02}-{hours:02}{minutes:02}{seconds:02}")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn time_of_day(unix_secs: u64) -> (u64, u64, u64) {
    let day = unix_secs % 86_400;
    (day / 3600, (day % 3600) / 60, day % 60)
}

/// Days since 1970-01-01 to a UTC civil date (Howard Hinnant's
/// civil_from_days), so session ids don't need a chrono dependency.
/// Also feeds the environment block's date ([`utc_date`]).
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Epoch, a leap day, and the second before midnight.
    #[test]
    fn utc_timestamp_carries_the_time_of_day() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(utc_timestamp(1_709_251_199), "2024-02-29T23:59:59Z");
    }

    #[test]
    fn utc_date_matches_known_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_782_864_000), "2026-07-01");
    }

    #[test]
    fn timestamp_ids_match_utc_civil_time() {
        assert_eq!(timestamp_id(0), "19700101-000000");
        // date -u -r 1783958400 → 2026-07-13 16:00:00 UTC
        assert_eq!(timestamp_id(1_783_958_400), "20260713-160000");
        // leap-year day: 2024-02-29 12:34:56 UTC
        assert_eq!(timestamp_id(1_709_209_496), "20240229-122456");
    }
}
