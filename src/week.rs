//! M-WEEK — pure local-week arithmetic and demo interval state.
//!
//! Nothing in this module reads a clock, OS, timezone, filesystem or renderer.
//! The caller supplies local wall-clock fields. Angles are clockwise from the
//! top, where Monday 00:00 is 0 degrees.

// START_MODULE_CONTRACT
//   PURPOSE: Compute an immutable WeekSnapshot and demo interval state from local date/time fields.
//   SCOPE: Monday-based week position, day percent, civil-date weekday, [Fri 20:00, Mon 08:00) demo boundaries.
//   DEPENDS: none
//   LINKS: M-WEEK, V-M-WEEK, M-PAPER, M-WINDOW
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   WeekSnapshot - immutable local-week reading consumed by renderer and shell.
//   DemoState - demo flag, membership, next boundary and remaining whole minutes.
//   DemoBoundary - edge of the demo interval that remaining_minutes counts to.
//   LocalDateTime - local wall-clock fields supplied only by the shell TimeSource.
//   WeekError - rejected local date/time fields.
//   WeekSnapshot::from_weekday - snapshot from day_index/hour/minute and the demo flag.
//   WeekSnapshot::from_local_time - snapshot from LocalDateTime and the demo flag.
//   WeekSnapshot::hour - local hour of day.
//   WeekSnapshot::minute - local minute of hour.
//   weekday_from_date - Monday=0 weekday for a validated civil date.
// END_MODULE_MAP

use std::fmt;

/// Number of days in a week.
pub const DAYS_PER_WEEK: u8 = 7;
/// Number of hours in a local day.
pub const HOURS_PER_DAY: u8 = 24;
/// Hour positions on the dial: exactly 168 (7 x 24).
pub const HOURS_PER_WEEK: u16 = 168;
/// Minutes in a local day.
pub const MINUTES_PER_DAY: u16 = 1440;
/// Minutes in the week: the full dial is 10080 local minutes.
pub const MINUTES_PER_WEEK: u16 = 10080;
/// First minute of the demo interval: Friday 20:00 (inclusive).
pub const DEMO_START_MINUTE: u16 = 6960;
/// Minute that ends the demo interval: Monday 08:00 (exclusive).
pub const DEMO_END_MINUTE: u16 = 480;
/// Minutes in one local hour.
const MINUTES_PER_HOUR: u16 = 60;

/// The edge of the demo interval that `DemoState::remaining_minutes` counts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DemoBoundary {
    /// Friday 20:00 local time (`DEMO_START_MINUTE`).
    Start,
    /// Monday 08:00 local time (`DEMO_END_MINUTE`).
    End,
}

impl DemoBoundary {
    // START_CONTRACT: DemoBoundary::minute_of_week
    //   PURPOSE: Map the boundary edge to its minute of week.
    //   INPUTS: { self: DemoBoundary - Start or End }
    //   OUTPUTS: { u16 - Start = 6960 (Fri 20:00), End = 480 (Mon 08:00) }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: DemoBoundary::minute_of_week
    /// Minute of week of this edge: Start = 6960, End = 480.
    pub const fn minute_of_week(self) -> u16 {
        match self {
            Self::Start => DEMO_START_MINUTE,
            Self::End => DEMO_END_MINUTE,
        }
    }
}

/// Demo mode data attached to every `WeekSnapshot`.
///
/// With `enabled == false` the mode is off: `active == false` and both
/// `boundary` and `remaining_minutes` are `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoState {
    /// True only when the demo flag (`--demo`) is present.
    pub enabled: bool,
    /// True inside the local half-open interval [Fri 20:00, Mon 08:00).
    pub active: bool,
    /// Boundary to which `remaining_minutes` counts; `None` when demo is off.
    pub boundary: Option<DemoBoundary>,
    /// Whole minutes until `boundary`; `None` when demo is off.
    pub remaining_minutes: Option<u16>,
}

impl DemoState {
    // START_CONTRACT: DemoState::disabled
    //   PURPOSE: Construct the fully disabled demo state used without --demo.
    //   INPUTS: { }
    //   OUTPUTS: { DemoState - enabled=false, active=false, boundary=None, remaining_minutes=None }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: DemoState::disabled
    /// Demo mode switched off: no ring, highlight, state or countdown.
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            active: false,
            boundary: None,
            remaining_minutes: None,
        }
    }
}

/// Local wall-clock fields as returned by a shell `TimeSource`.
///
/// `month` is 1..=12, `day` is 1..=31, `hour` is 0..=23, `minute` is 0..=59,
/// `second` is 0..=59 and `millisecond` is 0..=999. M-WEEK uses the date and
/// hour/minute fields; second and millisecond exist for minute-boundary scheduling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millisecond: u16,
}

/// One immutable reading of the local week.
///
/// All fields are public so tests and the pure Paper renderer can construct
/// the snapshot literally, without touching the clock or M-WEEK functions.
/// Values are expected to be consistent: `day_index` 0..=6 (Monday = 0),
/// `minute_of_week` 0..=10079, `minute_of_day` 0..=1439.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeekSnapshot {
    /// 0 = Monday, 1 = Tuesday, ..., 6 = Sunday.
    pub day_index: u8,
    /// 0..=10079; Monday 00:00 = 0.
    pub minute_of_week: u16,
    /// 0..=1439; local minute of `day_index`.
    pub minute_of_day: u16,
    /// Clockwise angle from the top in degrees: minute_of_week * 360 / 10080.
    pub angle_deg: f32,
    /// Share of the current local day elapsed, 0.0..=100.0 (percent).
    pub day_percent: f32,
    /// Demo mode fields; `demo.enabled == false` means the demo UI is absent.
    pub demo: DemoState,
}

impl WeekSnapshot {
    // START_CONTRACT: WeekSnapshot::from_weekday
    //   PURPOSE: Build a validated week snapshot from a Monday-based weekday and local hour/minute.
    //   INPUTS: { day_index: u8 - 0=Mon..6=Sun; hour: u8 - 0..=23; minute: u8 - 0..=59; demo_enabled: bool - --demo flag }
    //   OUTPUTS: { Result<WeekSnapshot, WeekError> - full snapshot or the first invalid field }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: WeekSnapshot::from_weekday
    pub fn from_weekday(
        day_index: u8,
        hour: u8,
        minute: u8,
        demo_enabled: bool,
    ) -> Result<Self, WeekError> {
        if day_index >= DAYS_PER_WEEK {
            return Err(WeekError::InvalidWeekday(day_index));
        }
        if hour >= HOURS_PER_DAY {
            return Err(WeekError::InvalidHour(hour));
        }
        if u16::from(minute) >= MINUTES_PER_HOUR {
            return Err(WeekError::InvalidMinute(minute));
        }

        let minute_of_day = u16::from(hour) * MINUTES_PER_HOUR + u16::from(minute);
        let minute_of_week = u16::from(day_index) * MINUTES_PER_DAY + minute_of_day;
        let angle_deg =
            (f64::from(minute_of_week) / f64::from(MINUTES_PER_WEEK) * 360.0) as f32;
        let day_percent =
            (f64::from(minute_of_day) / f64::from(MINUTES_PER_DAY) * 100.0) as f32;

        Ok(Self {
            day_index,
            minute_of_week,
            minute_of_day,
            angle_deg,
            day_percent,
            demo: demo_state(minute_of_week, demo_enabled),
        })
    }

    // START_CONTRACT: WeekSnapshot::from_local_time
    //   PURPOSE: Build a validated week snapshot from local civil date/time fields.
    //   INPUTS: { local: LocalDateTime - local wall-clock fields; demo_enabled: bool - --demo flag }
    //   OUTPUTS: { Result<WeekSnapshot, WeekError> - full snapshot or the first invalid field }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: WeekSnapshot::from_local_time
    pub fn from_local_time(local: LocalDateTime, demo_enabled: bool) -> Result<Self, WeekError> {
        let day_index = weekday_from_date(local.year, local.month, local.day)?;
        if local.hour >= HOURS_PER_DAY {
            return Err(WeekError::InvalidHour(local.hour));
        }
        if u16::from(local.minute) >= MINUTES_PER_HOUR {
            return Err(WeekError::InvalidMinute(local.minute));
        }
        if u16::from(local.second) >= MINUTES_PER_HOUR {
            return Err(WeekError::InvalidSecond(local.second));
        }
        if local.millisecond >= 1000 {
            return Err(WeekError::InvalidMillisecond(local.millisecond));
        }
        Self::from_weekday(day_index, local.hour, local.minute, demo_enabled)
    }

    // START_CONTRACT: WeekSnapshot::hour
    //   PURPOSE: Return the local hour of day derived from minute_of_day.
    //   INPUTS: { self: &WeekSnapshot }
    //   OUTPUTS: { u8 - 0..=23 }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: WeekSnapshot::hour
    pub fn hour(&self) -> u8 {
        (self.minute_of_day / 60) as u8
    }

    // START_CONTRACT: WeekSnapshot::minute
    //   PURPOSE: Return the local minute of hour derived from minute_of_day.
    //   INPUTS: { self: &WeekSnapshot }
    //   OUTPUTS: { u8 - 0..=59 }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: WeekSnapshot::minute
    pub fn minute(&self) -> u8 {
        (self.minute_of_day % 60) as u8
    }
}

// START_CONTRACT: weekday_from_date
//   PURPOSE: Return the Monday-based weekday of a valid local civil date.
//   INPUTS: { year: i32; month: u8 - 1..=12; day: u8 - 1..=days_in_month }
//   OUTPUTS: { Result<u8, WeekError> - 0=Monday..6=Sunday }
//   SIDE_EFFECTS: none
// END_CONTRACT: weekday_from_date
pub fn weekday_from_date(year: i32, month: u8, day: u8) -> Result<u8, WeekError> {
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return Err(WeekError::InvalidDate { year, month, day });
    }
    // Proleptic Gregorian calendar, including year 0 and negative years.
    // days_from_civil is 0 on 1970-01-01, a Thursday (Monday=0 => 3).
    let days = days_from_civil(year, month, day);
    Ok((days + 3).rem_euclid(7) as u8)
}

/// Demo state for a validated minute of week. Callers pass only 0..=10079.
fn demo_state(minute_of_week: u16, enabled: bool) -> DemoState {
    if !enabled {
        return DemoState::disabled();
    }

    if minute_of_week < DEMO_END_MINUTE {
        // Monday 00:00..07:59 is inside the interval; its end is in 480..=1 min.
        DemoState {
            enabled: true,
            active: true,
            boundary: Some(DemoBoundary::End),
            remaining_minutes: Some(DEMO_END_MINUTE - minute_of_week),
        }
    } else if minute_of_week < DEMO_START_MINUTE {
        // Monday 08:00..Friday 19:59 is outside; count down to the next start.
        DemoState {
            enabled: true,
            active: false,
            boundary: Some(DemoBoundary::Start),
            remaining_minutes: Some(DEMO_START_MINUTE - minute_of_week),
        }
    } else {
        // Friday 20:00..Sunday 23:59 is inside; the end is Monday 08:00 next week.
        DemoState {
            enabled: true,
            active: true,
            boundary: Some(DemoBoundary::End),
            remaining_minutes: Some(
                MINUTES_PER_WEEK - minute_of_week + DEMO_END_MINUTE,
            ),
        }
    }
}

/// Days in a Gregorian month for any year of the proleptic calendar.
fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Proleptic Gregorian leap-year rule, valid for negative years as well.
fn is_leap_year(year: i32) -> bool {
    year.rem_euclid(4) == 0 && (year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0)
}

/// Days since 1970-01-01 for a validated civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let year = i64::from(year);
    let month = i64::from(month);
    let day = i64::from(day);
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Rejected local fields. Each variant names the offending field/value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeekError {
    /// `day_index` is outside 0..=6 (Monday..Sunday).
    InvalidWeekday(u8),
    /// `hour` is outside 0..=23.
    InvalidHour(u8),
    /// `minute` is outside 0..=59.
    InvalidMinute(u8),
    /// `second` is outside 0..=59.
    InvalidSecond(u8),
    /// `millisecond` is outside 0..=999.
    InvalidMillisecond(u16),
    /// The civil date (year/month/day) does not exist.
    InvalidDate { year: i32, month: u8, day: u8 },
}

impl fmt::Display for WeekError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWeekday(day) => write!(f, "invalid day_index {day}: expected 0..=6"),
            Self::InvalidHour(hour) => write!(f, "invalid hour {hour}: expected 0..=23"),
            Self::InvalidMinute(minute) => {
                write!(f, "invalid minute {minute}: expected 0..=59")
            }
            Self::InvalidSecond(second) => {
                write!(f, "invalid second {second}: expected 0..=59")
            }
            Self::InvalidMillisecond(millisecond) => {
                write!(f, "invalid millisecond {millisecond}: expected 0..=999")
            }
            Self::InvalidDate { year, month, day } => {
                write!(f, "invalid date {year:04}-{month:02}-{day:02}")
            }
        }
    }
}

impl std::error::Error for WeekError {}
