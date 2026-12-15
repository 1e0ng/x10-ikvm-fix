//! Times as this tool writes them, all in UTC: the preview's log, the time it stops, and the `time_stamp` the BMC's
//! pages send with their requests, which a browser writes with JavaScript's `new Date ()`.

use std::time::{SystemTime, UNIX_EPOCH};

/// Now, in Unix time: seconds since 1970-01-01 UTC.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

/// A moment in UTC, as a calendar and a clock give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utc {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 for Sunday, to 6 for Saturday.
    pub weekday: u32,
}

const DAY: i64 = 86_400;

/// Unix time `at` in UTC: the date by Howard Hinnant's civil_from_days, valid for any day of the proleptic Gregorian
/// calendar.
pub fn utc(at: i64) -> Utc {
    let days = at.div_euclid(DAY);
    let seconds = at.rem_euclid(DAY) as u32;
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    // 1 Jan 1970 was a Thursday.
    let weekday = (days + 4).rem_euclid(7) as u32;
    Utc { year, month, day, hour: seconds / 3_600, minute: seconds % 3_600 / 60, second: seconds % 60, weekday }
}

/// The time of day of `at`, as the preview's log writes it: `14:03:22`, in UTC.
pub fn clock(at: i64) -> String {
    let time = utc(at);
    format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second)
}

/// `at` to the minute: `2026-12-16 14:03 UTC`.
pub fn shown(at: i64) -> String {
    let time = utc(at);
    format!("{}-{:02}-{:02} {:02}:{:02} UTC", time.year, time.month, time.day, time.hour, time.minute)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `at` as JavaScript's `new Date ()` writes it in a browser set to UTC, which the BMC's pages send as their
/// `time_stamp`: `Wed Dec 09 2026 07:04:05 GMT+0000 (Coordinated Universal Time)`.
pub fn js_date(at: i64) -> String {
    let time = utc(at);
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        DAYS[time.weekday as usize],
        MONTHS[(time.month - 1) as usize],
        time.day,
        time.year,
        time.hour,
        time.minute,
        time.second
    )
}
