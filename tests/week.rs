//! Contract tests for M-WEEK (C-PAPER-CLOCK / T-002).
//!
//! Every test supplies local fields directly: no clock, timezone, OS or I/O.

use std::collections::BTreeSet;

use w_clock::week::{
    weekday_from_date, DemoBoundary, DemoState, LocalDateTime, WeekError, WeekSnapshot,
    DAYS_PER_WEEK, DEMO_END_MINUTE, DEMO_START_MINUTE, HOURS_PER_DAY, HOURS_PER_WEEK,
    MINUTES_PER_DAY, MINUTES_PER_WEEK,
};

const MINUTES_PER_HOUR: u16 = 60;

fn local(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> LocalDateTime {
    LocalDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second: 0,
        millisecond: 0,
    }
}

fn at(day: u8, hour: u8, minute: u8, demo_enabled: bool) -> WeekSnapshot {
    WeekSnapshot::from_weekday(day, hour, minute, demo_enabled).expect("valid test fields")
}

fn approx_eq(actual: f32, expected: f32, what: &str) {
    assert!(
        (actual - expected).abs() <= 1.0e-4,
        "{what}: expected {expected}, got {actual}"
    );
}

fn expected_angle(minute_of_week: u16) -> f32 {
    (f64::from(minute_of_week) / f64::from(MINUTES_PER_WEEK) * 360.0) as f32
}

fn expected_day_percent(minute_of_day: u16) -> f32 {
    (f64::from(minute_of_day) / f64::from(MINUTES_PER_DAY) * 100.0) as f32
}

fn expected_demo(minute_of_week: u16, enabled: bool) -> DemoState {
    if !enabled {
        return DemoState::disabled();
    }
    let active = minute_of_week < DEMO_END_MINUTE || minute_of_week >= DEMO_START_MINUTE;
    if active {
        let remaining = if minute_of_week < DEMO_END_MINUTE {
            DEMO_END_MINUTE - minute_of_week
        } else {
            (MINUTES_PER_WEEK - minute_of_week) + DEMO_END_MINUTE
        };
        DemoState {
            enabled: true,
            active: true,
            boundary: Some(DemoBoundary::End),
            remaining_minutes: Some(remaining),
        }
    } else {
        DemoState {
            enabled: true,
            active: false,
            boundary: Some(DemoBoundary::Start),
            remaining_minutes: Some(DEMO_START_MINUTE - minute_of_week),
        }
    }
}

#[test]
fn constants_match_the_week_contract() {
    assert_eq!(DAYS_PER_WEEK, 7);
    assert_eq!(HOURS_PER_DAY, 24);
    assert_eq!(HOURS_PER_WEEK, 168);
    assert_eq!(MINUTES_PER_DAY, 1440);
    assert_eq!(MINUTES_PER_WEEK, 10080);
    assert_eq!(u16::from(DAYS_PER_WEEK) * u16::from(HOURS_PER_DAY), HOURS_PER_WEEK);
    assert_eq!(u16::from(HOURS_PER_WEEK) * MINUTES_PER_HOUR, MINUTES_PER_WEEK);
    assert_eq!(MINUTES_PER_DAY * u16::from(DAYS_PER_WEEK), MINUTES_PER_WEEK);

    // Friday 20:00 is hour 116 of the week; Monday 08:00 is minute 480.
    assert_eq!(DEMO_START_MINUTE, 4 * MINUTES_PER_DAY + 20 * MINUTES_PER_HOUR);
    assert_eq!(DEMO_START_MINUTE, 6960);
    assert_eq!(DEMO_END_MINUTE, 8 * MINUTES_PER_HOUR);
    assert_eq!(DEMO_END_MINUTE, 480);
    assert_eq!(DEMO_START_MINUTE / MINUTES_PER_HOUR, 116);
    assert_eq!(DEMO_END_MINUTE / MINUTES_PER_HOUR, 8);

    assert_eq!(DemoBoundary::Start.minute_of_week(), DEMO_START_MINUTE);
    assert_eq!(DemoBoundary::End.minute_of_week(), DEMO_END_MINUTE);
    assert_eq!(DemoState::default(), DemoState::disabled());
}

#[test]
fn reference_moments_match_the_acceptance_values() {
    let monday = at(0, 0, 0, false);
    assert_eq!(monday.day_index, 0);
    assert_eq!(monday.minute_of_week, 0);
    assert_eq!(monday.minute_of_day, 0);
    assert_eq!(monday.angle_deg, 0.0);
    assert_eq!(monday.day_percent, 0.0);
    assert_eq!(monday.hour(), 0);
    assert_eq!(monday.minute(), 0);
    assert_eq!(monday.demo, DemoState::disabled());

    // AC-03: Friday 16:00 -> minute 6720, pointer 240 degrees, 4 h to start.
    let friday_16 = at(4, 16, 0, true);
    assert_eq!(friday_16.day_index, 4);
    assert_eq!(friday_16.minute_of_week, 6720);
    assert_eq!(friday_16.minute_of_day, 16 * 60);
    assert_eq!(friday_16.angle_deg, 240.0);
    approx_eq(friday_16.day_percent, 66.6667, "Friday 16:00 day percent");
    assert_eq!(friday_16.hour(), 16);
    assert_eq!(friday_16.minute(), 0);
    assert!(friday_16.demo.enabled);
    assert!(!friday_16.demo.active);
    assert_eq!(friday_16.demo.boundary, Some(DemoBoundary::Start));
    assert_eq!(friday_16.demo.remaining_minutes, Some(240));
    assert_eq!(friday_16.demo.remaining_minutes.unwrap() / 60, 4);
    assert_eq!(at(4, 16, 0, false).demo, DemoState::disabled());

    // AC-03 accepts the local civil date too: 2024-01-05 was a Friday.
    let by_date = WeekSnapshot::from_local_time(local(2024, 1, 5, 16, 0), true).unwrap();
    assert_eq!(by_date, friday_16);

    // The last minute of the week: almost 360 degrees, still inside the demo.
    let sunday_last = at(6, 23, 59, true);
    assert_eq!(sunday_last.day_index, 6);
    assert_eq!(sunday_last.minute_of_week, 10079);
    assert_eq!(sunday_last.minute_of_day, 1439);
    assert_eq!(sunday_last.hour(), 23);
    assert_eq!(sunday_last.minute(), 59);
    approx_eq(sunday_last.angle_deg, 359.96428, "Sunday 23:59 angle");
    assert!(sunday_last.angle_deg < 360.0);
    approx_eq(sunday_last.day_percent, 99.93056, "Sunday 23:59 day percent");
    assert!(sunday_last.demo.active);
    assert_eq!(sunday_last.demo.boundary, Some(DemoBoundary::End));
    assert_eq!(sunday_last.demo.remaining_minutes, Some(481));

    // Noon is half a day: 50 percent, 231.42857 degrees, outside the demo.
    let friday_noon = at(4, 12, 0, true);
    assert_eq!(friday_noon.minute_of_week, 6480);
    assert_eq!(friday_noon.day_percent, 50.0);
    approx_eq(friday_noon.angle_deg, 231.42857, "Friday noon angle");
    assert!(!friday_noon.demo.active);
    assert_eq!(friday_noon.demo.boundary, Some(DemoBoundary::Start));
    assert_eq!(friday_noon.demo.remaining_minutes, Some(480));
}

#[test]
fn all_10080_minutes_follow_the_formulas_and_demo_state() {
    let mut minute_count = 0usize;
    let mut active_count = 0usize;
    let mut start_boundary_count = 0usize;
    let mut angles = Vec::with_capacity(MINUTES_PER_WEEK as usize);

    for day in 0..DAYS_PER_WEEK {
        for hour in 0..HOURS_PER_DAY {
            for minute in 0..60u8 {
                let mow = u16::from(day) * MINUTES_PER_DAY
                    + u16::from(hour) * MINUTES_PER_HOUR
                    + u16::from(minute);
                let mod_min = u16::from(hour) * MINUTES_PER_HOUR + u16::from(minute);

                let off = at(day, hour, minute, false);
                assert_eq!(off.day_index, day, "day_index at minute {mow}");
                assert_eq!(off.minute_of_week, mow, "minute_of_week at {day}/{hour}:{minute}");
                assert_eq!(off.minute_of_day, mod_min, "minute_of_day at {day}/{hour}:{minute}");
                assert_eq!(off.angle_deg, expected_angle(mow), "angle at minute {mow}");
                assert_eq!(
                    off.day_percent,
                    expected_day_percent(mod_min),
                    "day percent at minute {mow}"
                );
                assert_eq!(off.hour(), hour, "hour() at minute {mow}");
                assert_eq!(off.minute(), minute, "minute() at minute {mow}");
                assert_eq!(off.demo, DemoState::disabled(), "demo off at minute {mow}");

                let on = at(day, hour, minute, true);
                assert_eq!(on.day_index, day);
                assert_eq!(on.minute_of_week, mow);
                assert_eq!(on.minute_of_day, mod_min);
                assert_eq!(on.angle_deg, off.angle_deg);
                assert_eq!(on.day_percent, off.day_percent);
                assert_eq!(on.demo, expected_demo(mow, true), "demo on at minute {mow}");
                assert!(on.demo.enabled);
                assert!(on.demo.boundary.is_some(), "enabled demo has a boundary at {mow}");
                assert!(
                    on.demo.remaining_minutes.is_some(),
                    "enabled demo has a countdown at {mow}"
                );
                if on.demo.active {
                    active_count += 1;
                    assert_eq!(on.demo.boundary, Some(DemoBoundary::End));
                } else {
                    start_boundary_count += 1;
                    assert_eq!(on.demo.boundary, Some(DemoBoundary::Start));
                }

                angles.push(off.angle_deg);
                minute_count += 1;
            }
        }
    }

    assert_eq!(minute_count, 10_080);
    assert_eq!(angles.len(), MINUTES_PER_WEEK as usize);
    assert_eq!(active_count, 3_600, "the demo interval lasts 60 hours");
    assert_eq!(start_boundary_count, 6_480, "the rest of the week counts to Start");
    assert_eq!(angles[0], 0.0);
    assert!(angles.iter().all(|a| a.is_finite() && *a >= 0.0 && *a < 360.0));
    assert!(
        angles.windows(2).all(|pair| pair[0] < pair[1]),
        "all 10080 angles must be strictly increasing"
    );
}

#[test]
fn all_168_hour_positions_are_distinct_and_evenly_spaced() {
    let step = 360.0 / f32::from(HOURS_PER_WEEK);
    let mut seen = BTreeSet::new();
    let mut previous: Option<f32> = None;

    for hour_of_week in 0..HOURS_PER_WEEK {
        let day = (hour_of_week / u16::from(HOURS_PER_DAY)) as u8;
        let hour = (hour_of_week % u16::from(HOURS_PER_DAY)) as u8;
        let snap = at(day, hour, 0, false);
        assert_eq!(snap.day_index, day);
        assert_eq!(snap.minute_of_week, hour_of_week * MINUTES_PER_HOUR);
        assert_eq!(snap.minute_of_day, u16::from(hour) * MINUTES_PER_HOUR);
        assert!(seen.insert(snap.angle_deg.to_bits()), "hour angle repeats");
        approx_eq(
            snap.angle_deg,
            (f64::from(hour_of_week) * 360.0 / f64::from(HOURS_PER_WEEK)) as f32,
            "hour angle",
        );
        if let Some(previous) = previous {
            approx_eq(snap.angle_deg - previous, step, "hour step");
        }
        previous = Some(snap.angle_deg);
    }

    assert_eq!(seen.len(), 168);
    assert_eq!(HOURS_PER_WEEK, 168);

    // Seven equal 24-hour sectors: each day starts 360/7 degrees after the last.
    for day in 0..DAYS_PER_WEEK {
        let snap = at(day, 0, 0, false);
        assert_eq!(snap.minute_of_week, u16::from(day) * MINUTES_PER_DAY);
        approx_eq(
            snap.angle_deg,
            (f64::from(day) * 360.0 / f64::from(DAYS_PER_WEEK)) as f32,
            "day start angle",
        );
    }
}

#[test]
fn demo_boundaries_are_half_open() {
    // (day, hour, minute, minute_of_week, active, boundary, remaining)
    let cases: &[(u8, u8, u8, u16, bool, DemoBoundary, u16)] = &[
        (4, 19, 59, 6959, false, DemoBoundary::Start, 1),
        (4, 20, 0, 6960, true, DemoBoundary::End, 3600),
        (0, 7, 59, 479, true, DemoBoundary::End, 1),
        (0, 8, 0, 480, false, DemoBoundary::Start, 6480),
    ];

    for &(day, hour, minute, mow, active, boundary, remaining) in cases {
        let on = at(day, hour, minute, true);
        assert_eq!(on.minute_of_week, mow);
        assert!(on.demo.enabled);
        assert_eq!(on.demo.active, active, "active at minute {mow}");
        assert_eq!(on.demo.boundary, Some(boundary), "boundary at minute {mow}");
        assert_eq!(on.demo.remaining_minutes, Some(remaining), "remaining at {mow}");

        let off = at(day, hour, minute, false);
        assert_eq!(off.minute_of_week, mow);
        assert_eq!(off.demo, DemoState::disabled(), "demo off at minute {mow}");
    }

    // The neighbours confirm that the countdown changes by exactly one minute.
    assert_eq!(at(4, 19, 58, true).demo.remaining_minutes, Some(2));
    assert_eq!(at(4, 19, 59, true).demo.remaining_minutes, Some(1));
    assert_eq!(at(4, 20, 1, true).demo.remaining_minutes, Some(3599));
    assert_eq!(at(0, 7, 58, true).demo.remaining_minutes, Some(2));
    assert_eq!(at(0, 7, 59, true).demo.remaining_minutes, Some(1));
    assert_eq!(at(0, 8, 1, true).demo.remaining_minutes, Some(6479));
    assert_eq!(at(4, 20, 0, true).demo.remaining_minutes.unwrap() / 60, 60);
}

#[test]
fn demo_interval_is_one_block_through_sunday_midnight() {
    let active_minutes: Vec<u16> = (0..MINUTES_PER_WEEK)
        .filter(|&mow| {
            let day = (mow / MINUTES_PER_DAY) as u8;
            let rest = mow % MINUTES_PER_DAY;
            let hour = (rest / MINUTES_PER_HOUR) as u8;
            let minute = (rest % MINUTES_PER_HOUR) as u8;
            at(day, hour, minute, true).demo.active
        })
        .collect();
    let expected: Vec<u16> = (0..DEMO_END_MINUTE)
        .chain(DEMO_START_MINUTE..MINUTES_PER_WEEK)
        .collect();
    assert_eq!(active_minutes, expected);
    assert_eq!(active_minutes.len(), 3_600);

    // Sunday 23:59 and Monday 00:00 are consecutive minutes inside one interval.
    let before = at(6, 23, 59, true);
    let after = at(0, 0, 0, true);
    assert_eq!(before.minute_of_week + 1, MINUTES_PER_WEEK);
    assert_eq!(after.minute_of_week, 0);
    assert!(before.demo.active && after.demo.active);
    assert_eq!(before.demo.boundary, Some(DemoBoundary::End));
    assert_eq!(after.demo.boundary, Some(DemoBoundary::End));
    assert_eq!(before.demo.remaining_minutes, Some(481));
    assert_eq!(after.demo.remaining_minutes, Some(480));
    assert_eq!(
        before.demo.remaining_minutes.unwrap() - 1,
        after.demo.remaining_minutes.unwrap()
    );

    // Through a civil Sunday -> Monday and a year boundary.
    let sunday = WeekSnapshot::from_local_time(local(2023, 12, 31, 23, 59), true).unwrap();
    let monday = WeekSnapshot::from_local_time(local(2024, 1, 1, 0, 0), true).unwrap();
    assert_eq!(sunday.minute_of_week, 10079);
    assert_eq!(monday.minute_of_week, 0);
    assert!(sunday.demo.active && monday.demo.active);
}

#[test]
fn weekday_from_date_matches_known_calendar_dates() {
    let cases: &[(i32, u8, u8, u8)] = &[
        (1970, 1, 1, 3), // Thursday
        (2000, 1, 1, 5), // Saturday
        (2000, 2, 29, 1), // Tuesday, century leap day
        (1900, 1, 1, 0), // Monday
        (1900, 2, 28, 2), // Wednesday
        (1900, 3, 1, 3), // Thursday: 1900 is not a leap year
        (2021, 1, 1, 4), // Friday
        (2023, 12, 31, 6), // Sunday
        (2024, 1, 1, 0), // Monday
        (2024, 1, 5, 4), // Friday
        (2024, 1, 7, 6), // Sunday
        (2024, 1, 8, 0), // Monday
        (2024, 2, 29, 3), // Thursday
        (2024, 3, 1, 4), // Friday
        (2024, 12, 31, 1), // Tuesday
        (2025, 1, 1, 2), // Wednesday
        (2025, 12, 31, 2), // Wednesday
        (2026, 1, 1, 3), // Thursday
        (2026, 12, 25, 4), // Friday
        (2026, 12, 26, 5), // Saturday
        (2026, 12, 31, 3), // Thursday
        (2027, 1, 1, 4), // Friday
        (2038, 1, 19, 1), // Tuesday, past the 32-bit epoch
    ];
    for &(year, month, day, expected) in cases {
        assert_eq!(
            weekday_from_date(year, month, day),
            Ok(expected),
            "{year:04}-{month:02}-{day:02}"
        );
    }
}

fn walk_calendar_year(year: i32, month_lengths: [u8; 12], first_weekday: u8) -> u8 {
    let mut weekday = first_weekday;
    let mut days = 0u32;
    for (index, length) in month_lengths.into_iter().enumerate() {
        let month = index as u8 + 1;
        for day in 1..=length {
            assert_eq!(
                weekday_from_date(year, month, day),
                Ok(weekday),
                "{year:04}-{month:02}-{day:02}"
            );
            weekday = (weekday + 1) % DAYS_PER_WEEK;
            days += 1;
        }
    }
    assert_eq!(days, month_lengths.iter().map(|&length| u32::from(length)).sum::<u32>());
    weekday
}

#[test]
fn weekday_from_date_walks_all_dates_across_year_boundaries() {
    assert_eq!(
        walk_calendar_year(2023, [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31], 6),
        0, // 2024-01-01 Monday: 365 days later
    );
    assert_eq!(
        walk_calendar_year(2024, [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31], 0),
        2, // 2025-01-01 Wednesday: 366 days later
    );
    assert_eq!(
        walk_calendar_year(1900, [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31], 0),
        1, // 1901-01-01 Tuesday: 1900 is not a leap year
    );
    assert_eq!(
        walk_calendar_year(2000, [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31], 5),
        0, // 2001-01-01 Monday: 2000 is a leap year
    );
}

#[test]
fn weekday_from_date_rejects_impossible_dates() {
    let invalid: &[(i32, u8, u8)] = &[
        (2024, 0, 1),
        (2024, 13, 1),
        (2024, 1, 0),
        (2024, 1, 32),
        (2023, 2, 29),
        (1900, 2, 29),
        (2100, 2, 29),
        (2024, 2, 30),
        (2024, 4, 31),
        (2024, 6, 31),
        (2024, 9, 31),
        (2024, 11, 31),
        (2024, 0, 0),
        (2024, 255, 1),
    ];
    for &(year, month, day) in invalid {
        assert_eq!(
            weekday_from_date(year, month, day),
            Err(WeekError::InvalidDate { year, month, day }),
            "{year:04}-{month:02}-{day:02} must be rejected"
        );
    }
    assert!(weekday_from_date(2000, 2, 29).is_ok());
    assert!(weekday_from_date(2024, 2, 29).is_ok());
    assert!(weekday_from_date(2024, 1, 31).is_ok());
    assert!(weekday_from_date(2024, 4, 30).is_ok());
}

#[test]
fn from_local_time_maps_civil_fields_and_shares_weekday_arithmetic() {
    let friday = local(2024, 1, 5, 16, 0);
    assert_eq!(
        WeekSnapshot::from_local_time(friday, true).unwrap(),
        at(4, 16, 0, true)
    );
    assert_eq!(
        WeekSnapshot::from_local_time(friday, false).unwrap(),
        at(4, 16, 0, false)
    );

    // Valid seconds and milliseconds do not alter the week snapshot.
    let mut with_clock_fields = friday;
    with_clock_fields.second = 59;
    with_clock_fields.millisecond = 999;
    assert_eq!(
        WeekSnapshot::from_local_time(with_clock_fields, true).unwrap(),
        WeekSnapshot::from_local_time(friday, true).unwrap()
    );

    // The four boundaries expressed as real civil dates in January 2024.
    let friday_1959 = WeekSnapshot::from_local_time(local(2024, 1, 5, 19, 59), true).unwrap();
    assert!(friday_1959.demo.enabled && !friday_1959.demo.active);
    assert_eq!(friday_1959.demo.boundary, Some(DemoBoundary::Start));
    assert_eq!(friday_1959.demo.remaining_minutes, Some(1));

    let friday_2000 = WeekSnapshot::from_local_time(local(2024, 1, 5, 20, 0), true).unwrap();
    assert!(friday_2000.demo.active);
    assert_eq!(friday_2000.demo.boundary, Some(DemoBoundary::End));
    assert_eq!(friday_2000.demo.remaining_minutes, Some(3600));

    let monday_0759 = WeekSnapshot::from_local_time(local(2024, 1, 8, 7, 59), true).unwrap();
    assert!(monday_0759.demo.active);
    assert_eq!(monday_0759.demo.boundary, Some(DemoBoundary::End));
    assert_eq!(monday_0759.demo.remaining_minutes, Some(1));

    let monday_0800 = WeekSnapshot::from_local_time(local(2024, 1, 8, 8, 0), true).unwrap();
    assert!(!monday_0800.demo.active);
    assert_eq!(monday_0800.demo.boundary, Some(DemoBoundary::Start));
    assert_eq!(monday_0800.demo.remaining_minutes, Some(6480));

    for moment in [friday_1959, friday_2000, monday_0759, monday_0800] {
        assert!(moment.demo.enabled);
    }
}

#[test]
fn local_date_rollovers_advance_the_dial_by_one_minute() {
    // 2024 is a leap year: Wednesday 28 Feb -> Thursday 29 Feb -> Friday 1 Mar.
    let feb28 = WeekSnapshot::from_local_time(local(2024, 2, 28, 23, 59), false).unwrap();
    let feb29 = WeekSnapshot::from_local_time(local(2024, 2, 29, 0, 0), false).unwrap();
    let feb29_late = WeekSnapshot::from_local_time(local(2024, 2, 29, 23, 59), false).unwrap();
    let mar1 = WeekSnapshot::from_local_time(local(2024, 3, 1, 0, 0), false).unwrap();
    assert_eq!((feb28.day_index, feb28.minute_of_week), (2, 4319));
    assert_eq!((feb29.day_index, feb29.minute_of_week), (3, 4320));
    assert_eq!((feb29_late.day_index, feb29_late.minute_of_week), (3, 5759));
    assert_eq!((mar1.day_index, mar1.minute_of_week), (4, 5760));
    assert_eq!(feb28.minute_of_week + 1, feb29.minute_of_week);
    assert_eq!(feb29_late.minute_of_week + 1, mar1.minute_of_week);

    // 2023 is not a leap year: Tuesday 28 Feb -> Wednesday 1 Mar without Feb 29.
    let feb28_2023 = WeekSnapshot::from_local_time(local(2023, 2, 28, 23, 59), false).unwrap();
    let mar1_2023 = WeekSnapshot::from_local_time(local(2023, 3, 1, 0, 0), false).unwrap();
    assert_eq!((feb28_2023.day_index, feb28_2023.minute_of_week), (1, 2879));
    assert_eq!((mar1_2023.day_index, mar1_2023.minute_of_week), (2, 2880));
    assert_eq!(feb28_2023.minute_of_week + 1, mar1_2023.minute_of_week);

    // Year rollover and the wrap from the last week minute back to minute 0.
    let dec31 = WeekSnapshot::from_local_time(local(2023, 12, 31, 23, 59), false).unwrap();
    let jan1 = WeekSnapshot::from_local_time(local(2024, 1, 1, 0, 0), false).unwrap();
    assert_eq!((dec31.day_index, dec31.minute_of_week), (6, 10079));
    assert_eq!((jan1.day_index, jan1.minute_of_week), (0, 0));
    assert_eq!((dec31.minute_of_week + 1) % MINUTES_PER_WEEK, jan1.minute_of_week);
    assert_eq!(dec31.minute_of_day, 1439);
    assert_eq!(jan1.minute_of_day, 0);

    let dec31_2024 = WeekSnapshot::from_local_time(local(2024, 12, 31, 23, 59), false).unwrap();
    let jan1_2025 = WeekSnapshot::from_local_time(local(2025, 1, 1, 0, 0), false).unwrap();
    assert_eq!((dec31_2024.day_index, dec31_2024.minute_of_week), (1, 2879));
    assert_eq!((jan1_2025.day_index, jan1_2025.minute_of_week), (2, 2880));
    assert_eq!(dec31_2024.minute_of_week + 1, jan1_2025.minute_of_week);
}

#[test]
fn from_weekday_and_from_local_time_reject_invalid_fields() {
    assert_eq!(
        WeekSnapshot::from_weekday(7, 0, 0, true),
        Err(WeekError::InvalidWeekday(7))
    );
    assert_eq!(
        WeekSnapshot::from_weekday(255, 0, 0, false),
        Err(WeekError::InvalidWeekday(255))
    );
    assert_eq!(
        WeekSnapshot::from_weekday(0, 24, 0, false),
        Err(WeekError::InvalidHour(24))
    );
    assert_eq!(
        WeekSnapshot::from_weekday(0, 0, 60, false),
        Err(WeekError::InvalidMinute(60))
    );
    // The first invalid field in field order is reported.
    assert_eq!(
        WeekSnapshot::from_weekday(7, 24, 60, false),
        Err(WeekError::InvalidWeekday(7))
    );
    assert_eq!(
        WeekSnapshot::from_weekday(0, 24, 60, false),
        Err(WeekError::InvalidHour(24))
    );

    let good = local(2024, 1, 5, 16, 0);
    assert!(WeekSnapshot::from_local_time(good, true).is_ok());

    let mut bad = good;
    bad.month = 0;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidDate { year: 2024, month: 0, day: 5 })
    );
    let mut bad = good;
    bad.day = 32;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidDate { year: 2024, month: 1, day: 32 })
    );
    let mut bad = good;
    bad.month = 2;
    bad.day = 29;
    bad.year = 2023;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidDate { year: 2023, month: 2, day: 29 })
    );
    let mut bad = good;
    bad.hour = 24;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidHour(24))
    );
    let mut bad = good;
    bad.minute = 60;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidMinute(60))
    );
    let mut bad = good;
    bad.second = 60;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidSecond(60))
    );
    let mut bad = good;
    bad.millisecond = 1000;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidMillisecond(1000))
    );
    // A bad date wins over bad time fields because fields are checked in order.
    let mut bad = good;
    bad.month = 13;
    bad.hour = 24;
    assert_eq!(
        WeekSnapshot::from_local_time(bad, true),
        Err(WeekError::InvalidDate { year: 2024, month: 13, day: 5 })
    );

    // The extremes of every range are accepted.
    assert!(WeekSnapshot::from_weekday(0, 0, 0, true).is_ok());
    assert!(WeekSnapshot::from_weekday(6, 23, 59, true).is_ok());
    let mut edge = good;
    edge.hour = 23;
    edge.minute = 59;
    edge.second = 59;
    edge.millisecond = 999;
    assert!(WeekSnapshot::from_local_time(edge, true).is_ok());
}

#[test]
fn dst_wall_clock_jumps_do_not_deform_the_seven_by_24_dial() {
    // Spring forward in Europe/Berlin: 2024-03-31 02:00..02:59 did not exist.
    // The module gets local fields only, so the dial keeps its 7 x 24 structure.
    let before = WeekSnapshot::from_local_time(local(2024, 3, 31, 1, 59), true).unwrap();
    let after = WeekSnapshot::from_local_time(local(2024, 3, 31, 3, 0), true).unwrap();
    assert_eq!(before.day_index, 6);
    assert_eq!(after.day_index, 6);
    assert_eq!(before.minute_of_week, 8759);
    assert_eq!(after.minute_of_week, 8820);
    assert_eq!(after.minute_of_week - before.minute_of_week, 61);
    assert_eq!(before.minute_of_day, 119);
    assert_eq!(after.minute_of_day, 180);
    assert!(before.demo.active && after.demo.active);
    assert_eq!(before.demo.boundary, Some(DemoBoundary::End));
    assert_eq!(after.demo.boundary, Some(DemoBoundary::End));
    assert_eq!(HOURS_PER_WEEK, 168);
    assert_eq!(u16::from(DAYS_PER_WEEK) * u16::from(HOURS_PER_DAY), HOURS_PER_WEEK);

    // Fall back in Europe/Berlin: 2024-10-27 02:00..02:59 repeated, still Sunday.
    let first_0259 = WeekSnapshot::from_local_time(local(2024, 10, 27, 2, 59), true).unwrap();
    let second_0200 = WeekSnapshot::from_local_time(local(2024, 10, 27, 2, 0), true).unwrap();
    assert_eq!(first_0259.day_index, 6);
    assert_eq!(second_0200.day_index, 6);
    assert_eq!(first_0259.minute_of_week, 8819);
    assert_eq!(second_0200.minute_of_week, 8760);
    assert_eq!(first_0259.minute_of_week - second_0200.minute_of_week, 59);
    assert_eq!(
        first_0259.angle_deg,
        expected_angle(first_0259.minute_of_week)
    );
    assert_eq!(
        second_0200.angle_deg,
        expected_angle(second_0200.minute_of_week)
    );
}

#[test]
fn week_module_source_has_no_os_clock_or_io_dependencies() {
    let source = include_str!("../src/week.rs");
    for forbidden in [
        "std::time",
        "std::fs",
        "std::env",
        "std::net",
        "std::process",
        "std::thread",
        "SystemTime",
        "Instant",
        "chrono",
        "windows_sys",
        "windows-sys",
        "winapi",
        "GetLocalTime",
        "unsafe",
    ] {
        assert!(
            !source.contains(forbidden),
            "src/week.rs must stay free of {forbidden:?}"
        );
    }

    // Only std::fmt and std::error may appear in the pure module.
    for (start, _) in source.match_indices("std::") {
        let path = source[start..]
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
            .next()
            .unwrap();
        assert!(
            path.starts_with("std::fmt") || path.starts_with("std::error"),
            "unexpected std dependency in M-WEEK: {path}"
        );
    }
}
