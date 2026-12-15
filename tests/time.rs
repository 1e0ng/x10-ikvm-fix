//! Times in UTC (src/time.rs): the calendar from Unix time, the preview's clock, and the `time_stamp` the BMC's pages
//! send, as JavaScript's `new Date ()` writes it. Each date below as `date -u -r` gives it.

use x10_ikvm_fix::time::{Utc, clock, js_date, shown, utc};

fn date(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32, weekday: u32) -> Utc {
    Utc { year, month, day, hour, minute, second, weekday }
}

#[test]
fn unix_time_reads_as_the_utc_calendar_and_clock() {
    assert_eq!(utc(0), date(1970, 1, 1, 0, 0, 0, 4), "a Thursday");
    assert_eq!(utc(-1), date(1969, 12, 31, 23, 59, 59, 3));
    assert_eq!(utc(951_782_400), date(2000, 2, 29, 0, 0, 0, 2), "a leap day of a century's leap year");
    assert_eq!(utc(1_000_000_000), date(2001, 9, 9, 1, 46, 40, 0));
    assert_eq!(utc(1_700_000_000), date(2023, 11, 14, 22, 13, 20, 2));
    assert_eq!(utc(1_796_799_845), date(2026, 12, 9, 7, 4, 5, 3));
    assert_eq!(utc(253_402_300_799), date(9999, 12, 31, 23, 59, 59, 5));
    assert_eq!(utc(-62_135_596_800), date(1, 1, 1, 0, 0, 0, 1));
}

#[test]
fn the_log_and_the_pages_write_it_as_they_should() {
    assert_eq!(clock(1_796_799_845), "07:04:05");
    assert_eq!(shown(1_796_799_845), "2026-12-09 07:04 UTC");
    assert_eq!(js_date(1_796_799_845), "Wed Dec 09 2026 07:04:05 GMT+0000 (Coordinated Universal Time)");
    assert_eq!(js_date(951_782_400), "Tue Feb 29 2000 00:00:00 GMT+0000 (Coordinated Universal Time)");
}
