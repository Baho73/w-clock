//! Local calendar week anchored in an IANA time zone.
//!
//! A week is a local Monday 00:00 through the next local Monday 00:00. Its UTC
//! boundaries come from chrono-tz, so DST weeks are 167/169 hours long and are
//! never computed as a fixed 168-hour span.
//
// START_MODULE_CONTRACT
//   PURPOSE: Resolve a local Monday week in an IANA time zone into its real UTC boundaries.
//   SCOPE: Calendar date arithmetic and chrono-tz boundary resolution only; no network, storage or UI.
//   DEPENDS: none
//   LINKS: M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarWeek - Monday date + IANA zone with real UTC start/end boundaries.
//   local_day_start - start of a local calendar date as a UTC instant.
//   resolve_local_datetime - resolve a local wall-clock time in the week zone to UTC.
// END_MODULE_MAP

use std::fmt;

use chrono::{
    DateTime, Datelike, Days, Duration, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Utc, Weekday,
};
use chrono_tz::Tz;

use crate::error::CalendarError;

/// One local calendar week: Monday 00:00 (inclusive) to next Monday 00:00
/// (exclusive), expressed both as local dates and as real UTC instants.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CalendarWeek {
    monday: NaiveDate,
    timezone: Tz,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
}

impl CalendarWeek {
    /// Build a week from its Monday local date and an IANA time zone.
    ///
    /// A non-Monday date is rejected instead of being silently normalised.
    /// The UTC boundaries are the earliest instants whose local calendar date
    /// is that Monday (and the following Monday).
    pub fn from_monday(monday: NaiveDate, timezone: Tz) -> Result<Self, CalendarError> {
        if monday.weekday() != Weekday::Mon {
            return Err(CalendarError::InvalidWeek);
        }
        let next_monday = monday
            .checked_add_days(Days::new(7))
            .ok_or(CalendarError::InvalidWeek)?;
        let start_utc = local_day_start(monday, timezone)?;
        let end_utc = local_day_start(next_monday, timezone)?;
        Ok(Self {
            monday,
            timezone,
            start_utc,
            end_utc,
        })
    }

    /// Build the week that contains `date` in `timezone`.
    pub fn containing(date: NaiveDate, timezone: Tz) -> Result<Self, CalendarError> {
        let offset = i64::from(date.weekday().num_days_from_monday());
        let monday = date
            .checked_sub_days(Days::new(offset as u64))
            .ok_or(CalendarError::InvalidWeek)?;
        Self::from_monday(monday, timezone)
    }

    /// Local calendar date of the Monday that starts this week.
    pub fn monday(&self) -> NaiveDate {
        self.monday
    }

    /// The IANA time zone in which the week's local days are interpreted.
    pub fn timezone(&self) -> Tz {
        self.timezone
    }

    /// First instant of the week, inclusive.
    pub fn start_utc(&self) -> DateTime<Utc> {
        self.start_utc
    }

    /// First instant after the week, exclusive.
    pub fn end_utc(&self) -> DateTime<Utc> {
        self.end_utc
    }
}

impl fmt::Debug for CalendarWeek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Dates and zone names are personal data; Debug stays free of them.
        f.debug_struct("CalendarWeek")
            .field("monday", &"<redacted>")
            .field("timezone", &"<redacted>")
            .field("start_utc", &"<redacted>")
            .field("end_utc", &"<redacted>")
            .finish()
    }
}

/// Convert the start of a local calendar date to a UTC instant using `timezone`.
///
/// Midnight can be skipped or repeated by a DST transition. The earliest
/// instant whose local date is `date` wins: for a repeated midnight that is
/// the first occurrence, for a skipped midnight it is the first existing local
/// time of the day.
pub(crate) fn local_day_start(date: NaiveDate, timezone: Tz) -> Result<DateTime<Utc>, CalendarError> {
    let naive = date
        .and_hms_opt(0, 0, 0)
        .ok_or(CalendarError::InvalidWeek)?;
    match timezone.from_local_datetime(&naive) {
        LocalResult::Single(local) => Ok(local.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, second) => {
            Ok(first.min(second).with_timezone(&Utc))
        }
        LocalResult::None => {
            // Rare zones start a day after a midnight DST jump. Scan for the
            // first wall-clock time on that date that actually exists.
            for minutes in 1..=(24 * 60i64) {
                let candidate = naive + Duration::minutes(minutes);
                match timezone.from_local_datetime(&candidate) {
                    LocalResult::Single(local) => return Ok(local.with_timezone(&Utc)),
                    LocalResult::Ambiguous(first, second) => {
                        return Ok(first.min(second).with_timezone(&Utc));
                    }
                    LocalResult::None => {}
                }
            }
            Err(CalendarError::InvalidWeek)
        }
    }
}

/// Resolve a local wall-clock time in `timezone` to a UTC instant.
///
/// A repeated local time resolves to its earlier occurrence. A local time that
/// does not exist (inside a spring-forward gap) is a visible error, never a
/// silently shifted event.
pub(crate) fn resolve_local_datetime(
    naive: NaiveDateTime,
    timezone: Tz,
) -> Result<DateTime<Utc>, CalendarError> {
    match timezone.from_local_datetime(&naive) {
        LocalResult::Single(local) => Ok(local.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, second) => Ok(first.min(second).with_timezone(&Utc)),
        LocalResult::None => Err(CalendarError::InvalidCalendar(
            "local time does not exist in its time zone",
        )),
    }
}
