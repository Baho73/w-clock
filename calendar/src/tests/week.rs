use chrono::{Datelike, TimeZone, Timelike, Utc};
use chrono_tz::Tz;

use crate::{CalendarError, CalendarWeek};

fn date(year: i32, month: u32, day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn zone(name: &str) -> Tz {
    name.parse().unwrap()
}

#[test]
fn moscow_week_has_real_utc_boundaries_not_a_168_hour_guess() {
    let week = CalendarWeek::from_monday(date(2026, 12, 28), zone("Europe/Moscow")).unwrap();
    assert_eq!(week.monday(), date(2026, 12, 28));
    assert_eq!(week.timezone(), zone("Europe/Moscow"));
    assert_eq!(
        week.start_utc(),
        Utc.with_ymd_and_hms(2026, 12, 27, 21, 0, 0).unwrap()
    );
    assert_eq!(
        week.end_utc(),
        Utc.with_ymd_and_hms(2027, 1, 3, 21, 0, 0).unwrap()
    );
    assert_eq!((week.end_utc() - week.start_utc()).num_hours(), 168);
}

#[test]
fn dst_weeks_are_167_and_169_real_hours() {
    // US DST starts on 2026-03-08 and ends on 2026-11-01.
    let spring = CalendarWeek::from_monday(date(2026, 3, 2), zone("America/New_York")).unwrap();
    assert_eq!(
        spring.start_utc(),
        Utc.with_ymd_and_hms(2026, 3, 2, 5, 0, 0).unwrap()
    );
    assert_eq!(
        spring.end_utc(),
        Utc.with_ymd_and_hms(2026, 3, 9, 4, 0, 0).unwrap()
    );
    assert_eq!((spring.end_utc() - spring.start_utc()).num_hours(), 167);

    let fall = CalendarWeek::from_monday(date(2026, 10, 26), zone("America/New_York")).unwrap();
    assert_eq!(
        fall.start_utc(),
        Utc.with_ymd_and_hms(2026, 10, 26, 4, 0, 0).unwrap()
    );
    assert_eq!(
        fall.end_utc(),
        Utc.with_ymd_and_hms(2026, 11, 2, 5, 0, 0).unwrap()
    );
    assert_eq!((fall.end_utc() - fall.start_utc()).num_hours(), 169);

    let utc = CalendarWeek::from_monday(date(2026, 12, 28), Tz::UTC).unwrap();
    assert_eq!(utc.start_utc().hour(), 0);
    assert_eq!((utc.end_utc() - utc.start_utc()).num_hours(), 168);
}

#[test]
fn containing_finds_the_monday_and_non_mondays_are_rejected() {
    let friday = date(2027, 1, 1);
    assert_eq!(friday.weekday(), chrono::Weekday::Fri);
    let week = CalendarWeek::containing(friday, zone("Europe/Moscow")).unwrap();
    assert_eq!(week.monday(), date(2026, 12, 28));

    assert_eq!(
        CalendarWeek::from_monday(date(2026, 12, 29), zone("Europe/Moscow")).unwrap_err(),
        CalendarError::InvalidWeek
    );
    assert_eq!(
        CalendarWeek::from_monday(date(2026, 12, 27), Tz::UTC).unwrap_err(),
        CalendarError::InvalidWeek
    );
}

#[test]
fn a_half_hour_zone_is_not_rounded_to_whole_hours() {
    let week = CalendarWeek::from_monday(date(2026, 12, 28), zone("Asia/Kolkata")).unwrap();
    assert_eq!(
        week.start_utc(),
        Utc.with_ymd_and_hms(2026, 12, 27, 18, 30, 0).unwrap()
    );
    assert_eq!(
        week.end_utc(),
        Utc.with_ymd_and_hms(2027, 1, 3, 18, 30, 0).unwrap()
    );
}

#[test]
fn debug_keeps_week_dates_and_zone_private() {
    let week = CalendarWeek::from_monday(date(2026, 12, 28), zone("Europe/Moscow")).unwrap();
    let rendered = format!("{week:?}");
    assert!(rendered.contains("CalendarWeek"));
    for sensitive in ["2026", "12-28", "Moscow", "21:00"] {
        assert!(!rendered.contains(sensitive), "{sensitive} in {rendered}");
    }
}

#[test]
fn a_skipped_midnight_starts_the_week_at_the_first_existing_local_instant() {
    // Iran jumped from 00:00 to 01:00 on Monday 2021-03-22.
    let week = CalendarWeek::from_monday(date(2021, 3, 22), zone("Asia/Tehran")).unwrap();
    assert_eq!(
        week.start_utc(),
        Utc.with_ymd_and_hms(2021, 3, 21, 20, 30, 0).unwrap()
    );
    assert_eq!(
        week.end_utc(),
        Utc.with_ymd_and_hms(2021, 3, 28, 19, 30, 0).unwrap()
    );
    assert_eq!((week.end_utc() - week.start_utc()).num_hours(), 167);
}
