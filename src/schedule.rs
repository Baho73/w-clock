//! M-SCHEDULE — validated w-clock.schedule v1 documents and the local ring list.
//!
//! A schedule document is the editor export (schedule/schema.json plus
//! Engine.validate): immutable rules, calendar dates, zones and interval
//! lists. The local ring list is separate state: order, visibility, ring
//! color, thickness and the single countdown selection. Importing a document
//! only seeds that local state; the document file on disk is never written.
//!
//! This module is pure data, validation, calendar projection and countdown
//! arithmetic: no clock reads, file IO, geometry or UI. The dial week takes its
//! local offsets from a LocalOffset source; SystemLocalOffset is the Windows
//! adapter and tests use fixed or transition table sources.

// START_MODULE_CONTRACT
//   PURPOSE: Parse and validate w-clock.schedule v1 documents, embed the DeepSeek export, own the editable local schedule list, and project schedules onto the shared local week with a real-minute countdown.
//   SCOPE: Document shape and semantics per schedule/schema.json and Engine.validate; local ring order, visibility, color, thickness and one countdown selection; validated serde persistence; compiled date-ordinal rules, DST-aware local-week segments (0..=10080), UTC-to-local conversion and unbounded-week next-change search. No geometry, file IO or UI.
//   DEPENDS: none
//   LINKS: M-SCHEDULE, V-M-SCHEDULE, M-PAPER, M-WINDOW
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   SCHEDULE_TYPE, SCHEDULE_VERSION, MAX_SCHEDULE_BYTES - v1 document identity and size limit.
//   Interval - half-open [start, end) minute pair, 0 <= start < end <= 1440.
//   TimeZone - UTC, Europe/Moscow or Asia/Shanghai with the editor's fixed offset.
//   Country - CN, RU or NONE calendar owner.
//   Date - validated civil date; ordinal, from_ordinal and Monday=0 weekday helpers.
//   Calendar - country, covered years and inclusive holiday/workday date lists.
//   ExceptionPeriod - inclusive date span with its own intervals.
//   Schedule - validated v1 document; from_json, from_json_str, to_json, to_json_pretty, validate, deepseek.
//   DEEPSEEK_SCHEDULE_JSON - embedded schedule/deepseek.schedule.json export.
//   Ring - one local ring: schedule plus local color, thickness, visibility.
//   ScheduleList - ordered local rings (index 0 is the top ring) and countdown: Option<usize>.
//   ScheduleList::starter - first-run list with the DeepSeek ring and its seed countdown.
//   ScheduleList::add, replace, remove, move_up, move_down, set_visible, set_color, set_thickness, set_countdown.
//   ScheduleList::visible_rings, countdown_ring, validate, week_projections.
//   ScheduleError - field path plus explanation for schema/semantic/list errors.
//   ScheduleLoadError - too large, JSON or validation failure of an imported document.
//   is_valid_color - #RRGGBB check shared by documents and local ring colors.
//   DEFAULT_THICKNESS - 4 (initial ring thickness for a newly added schedule).
//   MINUTES_PER_WEEK - 10080 local dial minutes.
//   ScheduleRules - pre-parsed ordinal index; day_rule, active/reason lookups, project_week, countdown.
//   WeekProjection - half-open (u16, u16) segments on the shared local-Monday dial plus CalendarWarning.
//   Countdown - active/reason at a supplied real UTC minute, whole minutes until the next flip (None when never).
//   LocalOffset, FixedLocalOffset, SystemLocalOffset - UTC offset source; SystemLocalOffset::new(fallback), current(), failed()/take_failure() on API failure.
//   LocalDateTime - UTC minute converted to a local civil date and minute-of-day.
//   RuleReason, DayRule, CalendarWarning - rule precedence, per-day intervals and coverage warning.
//   local_datetime_at, week_monday, project_week, countdown - free-function entry points.
// END_MODULE_MAP

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The only accepted document type value.
pub const SCHEDULE_TYPE: &str = "w-clock.schedule";
/// The only accepted document version.
pub const SCHEDULE_VERSION: u32 = 1;
/// Largest accepted w-clock.schedule file: 1 MiB (1 048 576 bytes).
pub const MAX_SCHEDULE_BYTES: usize = 1024 * 1024;
/// Minutes in one local day; interval ends are exclusive.
pub const MINUTES_PER_DAY: u16 = 1440;
/// Smallest supported calendar year.
pub const SUPPORTED_MIN_YEAR: u16 = 2020;
/// Largest supported calendar year.
pub const SUPPORTED_MAX_YEAR: u16 = 2099;
/// Smallest local ring thickness.
pub const MIN_THICKNESS: u8 = 1;
/// Largest local ring thickness.
pub const MAX_THICKNESS: u8 = 16;
/// Thickness seeded for a newly added ring.
pub const DEFAULT_THICKNESS: u8 = 4;

/// One half-open [start, end) minute pair of a local day.
pub type Interval = [u16; 2];

/// The embedded editor export: the first-run DeepSeek ring template.
pub const DEEPSEEK_SCHEDULE_JSON: &str =
    include_str!("../schedule/deepseek.schedule.json");

/// Serialized input of one schedule. Every field is required; unknown fields
/// are rejected. Semantic checks live in Schedule::validate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Schedule {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub name: String,
    pub color: String,
    pub enabled: bool,
    pub countdown: bool,
    #[serde(rename = "timeZone")]
    pub time_zone: TimeZone,
    pub calendar: Calendar,
    pub week: [Vec<Interval>; 7],
    pub holiday: Vec<Interval>,
    pub workday: Vec<Interval>,
    pub exceptions: Vec<ExceptionPeriod>,
}

/// Calendar data of one schedule. Dates are inclusive and must be covered by
/// years.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Calendar {
    pub country: Country,
    pub years: Vec<u16>,
    pub holidays: Vec<Date>,
    pub workdays: Vec<Date>,
    #[serde(rename = "useWorkdays")]
    pub use_workdays: bool,
}

/// One inclusive exception date span with its own local-day intervals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExceptionPeriod {
    pub from: Date,
    pub to: Date,
    pub intervals: Vec<Interval>,
}

/// A validated civil date in the proleptic Gregorian calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

// ---- time zone and country -------------------------------------------------

/// The three zones the editor exports. Offsets repeat the editor engine's
/// fixed prototype offsets; these zones have no DST in 2020..=2099.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TimeZone {
    #[serde(rename = "UTC")]
    Utc,
    #[serde(rename = "Europe/Moscow")]
    EuropeMoscow,
    #[serde(rename = "Asia/Shanghai")]
    AsiaShanghai,
}

impl TimeZone {
    /// All accepted zones in schema order.
    pub const ALL: [TimeZone; 3] = [
        TimeZone::Utc,
        TimeZone::EuropeMoscow,
        TimeZone::AsiaShanghai,
    ];

    // START_CONTRACT: TimeZone::name
    //   PURPOSE: Return the exact schema/JSON name of the zone.
    //   INPUTS: { self: TimeZone }
    //   OUTPUTS: { &'static str - UTC, Europe/Moscow or Asia/Shanghai }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: TimeZone::name
    /// Exact schema and JSON name of this zone.
    pub const fn name(self) -> &'static str {
        match self {
            TimeZone::Utc => "UTC",
            TimeZone::EuropeMoscow => "Europe/Moscow",
            TimeZone::AsiaShanghai => "Asia/Shanghai",
        }
    }

    // START_CONTRACT: TimeZone::offset_minutes
    //   PURPOSE: Give the editor engine's fixed local offset for this zone.
    //   INPUTS: { self: TimeZone }
    //   OUTPUTS: { i32 - 0, 180 or 480 minutes east of UTC }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: TimeZone::offset_minutes
    /// Fixed local offset in minutes from UTC (0, 180 or 480).
    pub const fn offset_minutes(self) -> i32 {
        match self {
            TimeZone::Utc => 0,
            TimeZone::EuropeMoscow => 180,
            TimeZone::AsiaShanghai => 480,
        }
    }

    // START_CONTRACT: TimeZone::parse
    //   PURPOSE: Map an exact schema name back to a zone.
    //   INPUTS: { name: &str - UTC, Europe/Moscow or Asia/Shanghai }
    //   OUTPUTS: { Option<TimeZone> - None for any other spelling }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: TimeZone::parse
    /// Parse an exact schema name; unknown names give None.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|zone| zone.name() == name)
    }
}

impl fmt::Display for TimeZone {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// The calendar owner field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Country {
    #[serde(rename = "CN")]
    Cn,
    #[serde(rename = "RU")]
    Ru,
    #[serde(rename = "NONE")]
    None,
}

impl Country {
    /// All accepted values in schema order.
    pub const ALL: [Country; 3] = [Country::Cn, Country::Ru, Country::None];

    // START_CONTRACT: Country::name
    //   PURPOSE: Return the exact schema/JSON name of the calendar country.
    //   INPUTS: { self: Country }
    //   OUTPUTS: { &'static str - CN, RU or NONE }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Country::name
    /// Exact schema and JSON name of this country value.
    pub const fn name(self) -> &'static str {
        match self {
            Country::Cn => "CN",
            Country::Ru => "RU",
            Country::None => "NONE",
        }
    }
}

impl fmt::Display for Country {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

// ---- civil date ------------------------------------------------------------

impl Date {
    // START_CONTRACT: Date::new
    //   PURPOSE: Construct a valid civil date without any timezone or clock.
    //   INPUTS: { year: u16 - 1..=9999; month: u8 - 1..=12; day: u8 - valid day of month }
    //   OUTPUTS: { Option<Date> - None when the date does not exist }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Date::new
    /// Build a valid proleptic Gregorian date; nonexistent dates give None.
    pub fn new(year: u16, month: u8, day: u8) -> Option<Self> {
        if year == 0 || year > 9999 || !(1..=12).contains(&month) {
            return None;
        }
        if day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Self { year, month, day })
    }

    // START_CONTRACT: Date::parse
    //   PURPOSE: Parse one canonical ISO YYYY-MM-DD civil date.
    //   INPUTS: { text: &str - exactly four digits, two digits, two digits separated by hyphens }
    //   OUTPUTS: { Option<Date> - None for a malformed or nonexistent date }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Date::parse
    /// Parse a real date in canonical YYYY-MM-DD form.
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() != 10 || !text.is_ascii() {
            return None;
        }
        let bytes = text.as_bytes();
        if bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        if !bytes[..4].iter().all(u8::is_ascii_digit)
            || !bytes[5..7].iter().all(u8::is_ascii_digit)
            || !bytes[8..10].iter().all(u8::is_ascii_digit)
        {
            return None;
        }
        let year = text[0..4].parse::<u16>().ok()?;
        let month = text[5..7].parse::<u8>().ok()?;
        let day = text[8..10].parse::<u8>().ok()?;
        Self::new(year, month, day)
    }

    /// Calendar year, 1..=9999.
    pub const fn year(self) -> u16 {
        self.year
    }

    /// Calendar month, 1..=12.
    pub const fn month(self) -> u8 {
        self.month
    }

    /// Day of month, 1..=31.
    pub const fn day(self) -> u8 {
        self.day
    }

    // START_CONTRACT: Date::ordinal
    //   PURPOSE: Count days from the Unix civil epoch for range arithmetic.
    //   INPUTS: { self: Date }
    //   OUTPUTS: { i32 - days since 1970-01-01, negative before it }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Date::ordinal
    /// Days since 1970-01-01 (the civil epoch).
    pub fn ordinal(self) -> i32 {
        days_from_civil(
            i32::from(self.year),
            i32::from(self.month),
            i32::from(self.day),
        )
    }

    // START_CONTRACT: Date::from_ordinal
    //   PURPOSE: Rebuild a civil date from a Unix civil ordinal for date arithmetic.
    //   INPUTS: { ordinal: i32 - days since 1970-01-01 }
    //   OUTPUTS: { Option<Date> - None when the year is outside 1..=9999 }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Date::from_ordinal
    /// Rebuild a date from days since 1970-01-01 (inverse of Date::ordinal).
    pub fn from_ordinal(ordinal: i32) -> Option<Self> {
        Self::from_ordinal_i64(i64::from(ordinal))
    }

    fn from_ordinal_i64(ordinal: i64) -> Option<Self> {
        let (year, month, day) = civil_from_days(ordinal);
        if !(1..=9999).contains(&year) {
            return None;
        }
        Some(Self {
            year: year as u16,
            month,
            day,
        })
    }

    // START_CONTRACT: Date::weekday
    //   PURPOSE: Map a date to the Monday-based weekday used by the schedule week.
    //   INPUTS: { self: Date }
    //   OUTPUTS: { u8 - 0=Monday .. 6=Sunday }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Date::weekday
    /// Monday = 0 .. Sunday = 6.
    pub fn weekday(self) -> u8 {
        (self.ordinal() + 3).rem_euclid(7) as u8
    }

    /// Canonical ISO YYYY-MM-DD spelling.
    pub fn to_iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl fmt::Display for Date {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl Serialize for Date {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Date {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Date::parse(&text)
            .ok_or_else(|| serde::de::Error::custom("expected a real date YYYY-MM-DD"))
    }
}

fn is_leap_year(year: u16) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil calendar algorithm: days since 1970-01-01.
fn days_from_civil(year: i32, month: i32, day: i32) -> i32 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's inverse civil calendar algorithm: y/m/d from an ordinal.
fn civil_from_days(ordinal: i64) -> (i64, u8, u8) {
    let z = ordinal + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    (year, month as u8, day as u8)
}

// ---- errors ----------------------------------------------------------------

/// A schema, semantic or ring-list violation. The path is in document or list
/// notation ("week[0][1]", "calendar.holidays[3]", "rings[0].thickness").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleError {
    pub path: String,
    pub message: String,
}

impl ScheduleError {
    fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }

    fn prefixed(&self, prefix: &str) -> Self {
        let path = if self.path.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix}.{}", self.path)
        };
        Self {
            path,
            message: self.message.clone(),
        }
    }
}

impl fmt::Display for ScheduleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            formatter.write_str(&self.message)
        } else {
            write!(formatter, "{}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for ScheduleError {}

/// A rejected import: over 1 MiB, not JSON, or structurally/semantically invalid.
#[derive(Debug)]
pub enum ScheduleLoadError {
    TooLarge { size: usize, limit: usize },
    Json(serde_json::Error),
    Invalid(ScheduleError),
}

impl fmt::Display for ScheduleLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScheduleLoadError::TooLarge { size, limit } => write!(
                formatter,
                "schedule file is {size} bytes; the limit is {limit} bytes (1 MiB)"
            ),
            ScheduleLoadError::Json(error) => write!(formatter, "{error}"),
            ScheduleLoadError::Invalid(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ScheduleLoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ScheduleLoadError::TooLarge { .. } => None,
            ScheduleLoadError::Json(error) => Some(error),
            ScheduleLoadError::Invalid(error) => Some(error),
        }
    }
}

// ---- private wire representation ------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSchedule {
    #[serde(rename = "type")]
    kind: String,
    version: u32,
    name: String,
    color: String,
    enabled: bool,
    countdown: bool,
    #[serde(rename = "timeZone")]
    time_zone: TimeZone,
    calendar: RawCalendar,
    week: Vec<Vec<Interval>>,
    holiday: Vec<Interval>,
    workday: Vec<Interval>,
    exceptions: Vec<RawException>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCalendar {
    country: Country,
    years: Vec<u16>,
    holidays: Vec<String>,
    workdays: Vec<String>,
    #[serde(rename = "useWorkdays")]
    use_workdays: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawException {
    from: String,
    to: String,
    intervals: Vec<Interval>,
}

fn parse_supported_date(text: &str, path: &str) -> Result<Date, ScheduleError> {
    let Some(date) = Date::parse(text) else {
        return Err(ScheduleError::new(
            path,
            format!("expected a real date YYYY-MM-DD, got {text:?}"),
        ));
    };
    check_supported_date(date, path)?;
    Ok(date)
}

fn check_supported_date(date: Date, path: &str) -> Result<(), ScheduleError> {
    if !(SUPPORTED_MIN_YEAR..=SUPPORTED_MAX_YEAR).contains(&date.year()) {
        return Err(ScheduleError::new(
            path,
            format!(
                "year {} is outside the supported range {SUPPORTED_MIN_YEAR}..={SUPPORTED_MAX_YEAR}",
                date.year()
            ),
        ));
    }
    Ok(())
}

impl TryFrom<RawCalendar> for Calendar {
    type Error = ScheduleError;

    fn try_from(raw: RawCalendar) -> Result<Self, Self::Error> {
        let mut holidays = Vec::with_capacity(raw.holidays.len());
        for (index, text) in raw.holidays.iter().enumerate() {
            holidays.push(parse_supported_date(
                text,
                &format!("calendar.holidays[{index}]"),
            )?);
        }
        let mut workdays = Vec::with_capacity(raw.workdays.len());
        for (index, text) in raw.workdays.iter().enumerate() {
            workdays.push(parse_supported_date(
                text,
                &format!("calendar.workdays[{index}]"),
            )?);
        }
        let calendar = Calendar {
            country: raw.country,
            years: raw.years,
            holidays,
            workdays,
            use_workdays: raw.use_workdays,
        };
        validate_calendar(&calendar, "calendar")?;
        Ok(calendar)
    }
}

impl TryFrom<RawSchedule> for Schedule {
    type Error = ScheduleError;

    fn try_from(raw: RawSchedule) -> Result<Self, Self::Error> {
        let RawSchedule {
            kind,
            version,
            name,
            color,
            enabled,
            countdown,
            time_zone,
            calendar,
            week,
            holiday,
            workday,
            exceptions,
        } = raw;

        let calendar = Calendar::try_from(calendar)?;

        let week: [Vec<Interval>; 7] = week.try_into().map_err(|days: Vec<Vec<Interval>>| {
            ScheduleError::new(
                "week",
                format!(
                    "expected exactly 7 days, Monday through Sunday; got {} days",
                    days.len()
                ),
            )
        })?;

        let mut periods = Vec::with_capacity(exceptions.len());
        for (index, exception) in exceptions.into_iter().enumerate() {
            let at = format!("exceptions[{index}]");
            let from = parse_supported_date(&exception.from, &format!("{at}.from"))?;
            let to = parse_supported_date(&exception.to, &format!("{at}.to"))?;
            periods.push(ExceptionPeriod {
                from,
                to,
                intervals: exception.intervals,
            });
        }

        let schedule = Schedule {
            kind,
            version,
            name,
            color,
            enabled,
            countdown,
            time_zone,
            calendar,
            week,
            holiday,
            workday,
            exceptions: periods,
        };
        schedule.validate()?;
        Ok(schedule)
    }
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawSchedule::deserialize(deserializer)?;
        Schedule::try_from(raw).map_err(serde::de::Error::custom)
    }
}

// ---- validation ------------------------------------------------------------

/// A valid #RRGGBB color: exactly one hash and six ASCII hex digits.
///
/// START_CONTRACT: is_valid_color
///   PURPOSE: Shared #RRGGBB check for document and local ring colors.
///   INPUTS: { value: &str - candidate color text }
///   OUTPUTS: { bool - true for #RRGGBB with ASCII hex digits }
///   SIDE_EFFECTS: none
/// END_CONTRACT: is_valid_color
pub fn is_valid_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn validate_intervals(intervals: &[Interval], path: &str) -> Result<(), ScheduleError> {
    let mut previous_end: Option<u16> = None;
    for (index, pair) in intervals.iter().enumerate() {
        let at = format!("{path}[{index}]");
        let [start, end] = *pair;
        if start > MINUTES_PER_DAY {
            return Err(ScheduleError::new(
                format!("{at}[0]"),
                "start minute must be within 0..=1440",
            ));
        }
        if end > MINUTES_PER_DAY {
            return Err(ScheduleError::new(
                format!("{at}[1]"),
                "end minute must be within 0..=1440",
            ));
        }
        if start >= end {
            return Err(ScheduleError::new(
                at,
                "start must be less than end (half-open [start, end))",
            ));
        }
        if let Some(previous_end) = previous_end {
            if start < previous_end {
                return Err(ScheduleError::new(
                    at,
                    "intervals must be sorted and non-overlapping (adjacent allowed)",
                ));
            }
        }
        previous_end = Some(end);
    }
    Ok(())
}

fn validate_calendar(calendar: &Calendar, prefix: &str) -> Result<(), ScheduleError> {
    let mut seen_years = HashSet::new();
    for (index, year) in calendar.years.iter().copied().enumerate() {
        let at = format!("{prefix}.years[{index}]");
        if !(SUPPORTED_MIN_YEAR..=SUPPORTED_MAX_YEAR).contains(&year) {
            return Err(ScheduleError::new(
                at,
                format!(
                    "year {year} is outside the supported range {SUPPORTED_MIN_YEAR}..={SUPPORTED_MAX_YEAR}"
                ),
            ));
        }
        if !seen_years.insert(year) {
            return Err(ScheduleError::new(at, format!("year {year} is repeated")));
        }
    }

    for (field, dates) in [
        ("holidays", &calendar.holidays),
        ("workdays", &calendar.workdays),
    ] {
        let mut seen_dates = HashSet::new();
        for (index, date) in dates.iter().copied().enumerate() {
            let at = format!("{prefix}.{field}[{index}]");
            check_supported_date(date, &at)?;
            if !seen_dates.insert(date) {
                return Err(ScheduleError::new(at, format!("date {date} is repeated")));
            }
            if !seen_years.contains(&date.year()) {
                return Err(ScheduleError::new(
                    at,
                    format!("date {date} is not covered by calendar.years"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_exceptions(exceptions: &[ExceptionPeriod]) -> Result<(), ScheduleError> {
    let mut spans: Vec<(i32, i32, usize)> = Vec::with_capacity(exceptions.len());
    for (index, exception) in exceptions.iter().enumerate() {
        let at = format!("exceptions[{index}]");
        check_supported_date(exception.from, &format!("{at}.from"))?;
        check_supported_date(exception.to, &format!("{at}.to"))?;
        if exception.from > exception.to {
            return Err(ScheduleError::new(
                at,
                "from must not be later than to (both boundaries are inclusive)",
            ));
        }
        validate_intervals(&exception.intervals, &format!("{at}.intervals"))?;
        spans.push((
            exception.from.ordinal(),
            exception.to.ordinal(),
            index,
        ));
    }

    spans.sort_by_key(|&(from, to, _)| (from, to));
    let mut furthest: Option<(i32, usize)> = None;
    for (from, to, index) in spans {
        if let Some((furthest_to, other)) = furthest {
            if from <= furthest_to {
                return Err(ScheduleError::new(
                    "exceptions",
                    format!(
                        "periods {}..{} and {}..{} overlap (inclusive boundaries)",
                        exceptions[other].from,
                        exceptions[other].to,
                        exceptions[index].from,
                        exceptions[index].to
                    ),
                ));
            }
        }
        if furthest.is_none_or(|(furthest_to, _)| to > furthest_to) {
            furthest = Some((to, index));
        }
    }
    Ok(())
}

impl Schedule {
    // START_CONTRACT: Schedule::validate
    //   PURPOSE: Re-check all schema shape and Engine.validate semantics on an in-memory document.
    //   INPUTS: { self: &Schedule - document fields, possibly mutated after construction }
    //   OUTPUTS: { Result<(), ScheduleError> - first violation with its field path }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Schedule::validate
    /// Re-validate the complete document against schema v1 and Engine.validate.
    pub fn validate(&self) -> Result<(), ScheduleError> {
        if self.kind != SCHEDULE_TYPE {
            return Err(ScheduleError::new(
                "type",
                format!("expected \"{SCHEDULE_TYPE}\""),
            ));
        }
        if self.version != SCHEDULE_VERSION {
            return Err(ScheduleError::new(
                "version",
                format!("expected {SCHEDULE_VERSION}"),
            ));
        }
        if self.name.trim().is_empty() {
            return Err(ScheduleError::new(
                "name",
                "expected a non-empty string (not only whitespace)",
            ));
        }
        if !is_valid_color(&self.color) {
            return Err(ScheduleError::new("color", "expected color #RRGGBB"));
        }
        validate_calendar(&self.calendar, "calendar")?;
        for (day, intervals) in self.week.iter().enumerate() {
            validate_intervals(intervals, &format!("week[{day}]"))?;
        }
        validate_intervals(&self.holiday, "holiday")?;
        validate_intervals(&self.workday, "workday")?;
        validate_exceptions(&self.exceptions)?;
        Ok(())
    }

    // START_CONTRACT: Schedule::from_json
    //   PURPOSE: Import a schedule JSON document up to 1 MiB, validate it and return the typed model.
    //   INPUTS: { bytes: &[u8] - raw file bytes; UTF-8 BOM is accepted }
    //   OUTPUTS: { Result<Schedule, ScheduleLoadError> - parsed document or an explained failure }
    //   SIDE_EFFECTS: none (the source bytes are never modified)
    // END_CONTRACT: Schedule::from_json
    /// Parse and validate one JSON document; files larger than 1 MiB are rejected.
    pub fn from_json(bytes: &[u8]) -> Result<Self, ScheduleLoadError> {
        if bytes.len() > MAX_SCHEDULE_BYTES {
            return Err(ScheduleLoadError::TooLarge {
                size: bytes.len(),
                limit: MAX_SCHEDULE_BYTES,
            });
        }
        let bytes = bytes
            .strip_prefix(&[0xEF, 0xBB, 0xBF][..])
            .unwrap_or(bytes);
        let raw: RawSchedule = serde_json::from_slice(bytes).map_err(ScheduleLoadError::Json)?;
        Schedule::try_from(raw).map_err(ScheduleLoadError::Invalid)
    }

    // START_CONTRACT: Schedule::from_json_str
    //   PURPOSE: Import a schedule JSON text up to 1 MiB with the same validation as from_json.
    //   INPUTS: { text: &str - JSON document text; an initial BOM character is accepted }
    //   OUTPUTS: { Result<Schedule, ScheduleLoadError> - parsed document or an explained failure }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Schedule::from_json_str
    /// Parse and validate one JSON text; the same 1 MiB limit applies.
    pub fn from_json_str(text: &str) -> Result<Self, ScheduleLoadError> {
        if text.len() > MAX_SCHEDULE_BYTES {
            return Err(ScheduleLoadError::TooLarge {
                size: text.len(),
                limit: MAX_SCHEDULE_BYTES,
            });
        }
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let raw: RawSchedule = serde_json::from_str(text).map_err(ScheduleLoadError::Json)?;
        Schedule::try_from(raw).map_err(ScheduleLoadError::Invalid)
    }

    // START_CONTRACT: Schedule::to_json
    //   PURPOSE: Serialize the validated document back to compact w-clock.schedule v1 JSON.
    //   INPUTS: { self: &Schedule }
    //   OUTPUTS: { String - JSON in schema field order }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Schedule::to_json
    /// Serialize as compact JSON in schema field order.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("validated schedule serialization cannot fail")
    }

    // START_CONTRACT: Schedule::to_json_pretty
    //   PURPOSE: Serialize the validated document as readable JSON for export or inspection.
    //   INPUTS: { self: &Schedule }
    //   OUTPUTS: { String - two-space indented JSON }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Schedule::to_json_pretty
    /// Serialize as two-space indented JSON.
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("validated schedule serialization cannot fail")
    }

    // START_CONTRACT: Schedule::deepseek
    //   PURPOSE: Return the embedded DeepSeek export used as the first-run ring template.
    //   INPUTS: { }
    //   OUTPUTS: { Schedule - validated copy of schedule/deepseek.schedule.json }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Schedule::deepseek
    /// Parsed copy of the bundled DeepSeek export.
    pub fn deepseek() -> Self {
        match Schedule::from_json(DEEPSEEK_SCHEDULE_JSON.as_bytes()) {
            Ok(schedule) => schedule,
            Err(error) => panic!("embedded DeepSeek schedule is invalid: {error}"),
        }
    }
}

// ---- local ring list -------------------------------------------------------

/// One local ring: the imported document plus user-owned appearance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ring {
    pub schedule: Schedule,
    /// Local ring color, #RRGGBB.
    pub color: String,
    /// Local thickness, 1..=16 logical pixels at D=640.
    pub thickness: u8,
    /// Local visibility. Hidden rings take no dial space and cannot count down.
    pub visible: bool,
}

/// Ordered local ring list. Index 0 is the top of the list: the top visible
/// ring is the outermost. The countdown is one visible index or None.
///
/// The public fields are the persisted shape. Use the mutation methods to keep
/// the countdown invariant, and validate() before saving or after edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct ScheduleList {
    pub rings: Vec<Ring>,
    pub countdown: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScheduleList {
    rings: Vec<RawRing>,
    #[serde(default)]
    countdown: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRing {
    schedule: Schedule,
    color: String,
    thickness: u8,
    visible: bool,
}

impl<'de> Deserialize<'de> for ScheduleList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawScheduleList::deserialize(deserializer)?;
        let list = ScheduleList {
            rings: raw
                .rings
                .into_iter()
                .map(|ring| Ring {
                    schedule: ring.schedule,
                    color: ring.color,
                    thickness: ring.thickness,
                    visible: ring.visible,
                })
                .collect(),
            countdown: raw.countdown,
        };
        list.validate().map_err(serde::de::Error::custom)?;
        Ok(list)
    }
}

impl ScheduleList {
    // START_CONTRACT: ScheduleList::new
    //   PURPOSE: Create the empty list with no countdown.
    //   INPUTS: { }
    //   OUTPUTS: { ScheduleList - no rings, countdown None }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleList::new
    /// Empty list: no rings and no countdown.
    pub fn new() -> Self {
        Self::default()
    }

    // START_CONTRACT: ScheduleList::starter
    //   PURPOSE: Build the first-run list: one visible DeepSeek ring, thickness 4, with its countdown seeded from the export.
    //   INPUTS: { }
    //   OUTPUTS: { ScheduleList - single DeepSeek ring, countdown Some(0) }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleList::starter
    /// First-run template: the embedded DeepSeek ring with seeded view state.
    pub fn starter() -> Self {
        let mut list = Self::new();
        list.add(Schedule::deepseek())
            .expect("embedded DeepSeek schedule must validate");
        list
    }

    /// Number of rings, hidden ones included.
    pub fn len(&self) -> usize {
        self.rings.len()
    }

    /// True when the list has no rings.
    pub fn is_empty(&self) -> bool {
        self.rings.is_empty()
    }

    // START_CONTRACT: ScheduleList::add
    //   PURPOSE: Validate and append a schedule as a new ring; seed its color, visibility, thickness and (when free) countdown.
    //   INPUTS: { self: &mut ScheduleList; schedule: Schedule - parsed document }
    //   OUTPUTS: { Result<usize, ScheduleError> - index of the appended ring; list unchanged on error }
    //   SIDE_EFFECTS: mutates the in-memory list; an existing countdown is never displaced }
    // END_CONTRACT: ScheduleList::add
    /// Append a validated ring. Its initial appearance comes from the document:
    /// color = document color, visible = enabled, thickness = 4, and the
    /// countdown is selected only when countdown = true, the ring is visible and
    /// no countdown exists yet.
    pub fn add(&mut self, schedule: Schedule) -> Result<usize, ScheduleError> {
        schedule.validate()?;
        let visible = schedule.enabled;
        let wants_countdown = schedule.countdown;
        let ring = Ring {
            color: schedule.color.clone(),
            thickness: DEFAULT_THICKNESS,
            visible,
            schedule,
        };
        self.rings.push(ring);
        let index = self.rings.len() - 1;
        if self.countdown.is_none() && visible && wants_countdown {
            self.countdown = Some(index);
        }
        Ok(index)
    }

    // START_CONTRACT: ScheduleList::replace
    //   PURPOSE: Replace the rules of the ring at index while preserving its local color, thickness, visibility and countdown membership.
    //   INPUTS: { self: &mut ScheduleList; index: usize; schedule: Schedule - new parsed document }
    //   OUTPUTS: { Result<(), ScheduleError> - list unchanged on invalid schedule or index }
    //   SIDE_EFFECTS: mutates only rings[index].schedule }
    // END_CONTRACT: ScheduleList::replace
    /// Replace the schedule of one ring, keeping its local appearance and
    /// countdown selection (including a hidden ring staying hidden).
    pub fn replace(&mut self, index: usize, schedule: Schedule) -> Result<(), ScheduleError> {
        schedule.validate()?;
        if index >= self.rings.len() {
            return Err(ScheduleError::new(
                format!("rings[{index}]"),
                format!(
                    "no ring at index {index} (list has {} rings)",
                    self.rings.len()
                ),
            ));
        }
        self.rings[index].schedule = schedule;
        Ok(())
    }

    // START_CONTRACT: ScheduleList::remove
    //   PURPOSE: Remove the ring at index, clear a countdown on it, and shift countdown indices after it.
    //   INPUTS: { self: &mut ScheduleList; index: usize }
    //   OUTPUTS: { Option<Ring> - the removed ring, or None for an absent index }
    //   SIDE_EFFECTS: shrinks rings; updates countdown }
    // END_CONTRACT: ScheduleList::remove
    /// Remove one ring. Removing the countdown ring clears the countdown; later
    /// countdown indices shift down with their ring.
    pub fn remove(&mut self, index: usize) -> Option<Ring> {
        if index >= self.rings.len() {
            return None;
        }
        let removed = self.rings.remove(index);
        match self.countdown {
            Some(selected) if selected == index => self.countdown = None,
            Some(selected) if selected > index => self.countdown = Some(selected - 1),
            _ => {}
        }
        Some(removed)
    }

    // START_CONTRACT: ScheduleList::move_up
    //   PURPOSE: Swap a ring with the one above it (toward the list top, the outer ring) and keep the countdown on the same ring.
    //   INPUTS: { self: &mut ScheduleList; index: usize }
    //   OUTPUTS: { bool - true when two rings were swapped }
    //   SIDE_EFFECTS: swaps rings[index] and rings[index - 1]; follows countdown }
    // END_CONTRACT: ScheduleList::move_up
    /// Move a ring one row up (outward). Returns false at the top or for an absent index.
    pub fn move_up(&mut self, index: usize) -> bool {
        if index == 0 || index >= self.rings.len() {
            return false;
        }
        self.rings.swap(index, index - 1);
        match self.countdown {
            Some(selected) if selected == index => self.countdown = Some(index - 1),
            Some(selected) if selected == index - 1 => self.countdown = Some(index),
            _ => {}
        }
        true
    }

    // START_CONTRACT: ScheduleList::move_down
    //   PURPOSE: Swap a ring with the one below it (toward the list bottom, the inner ring) and keep the countdown on the same ring.
    //   INPUTS: { self: &mut ScheduleList; index: usize }
    //   OUTPUTS: { bool - true when two rings were swapped }
    //   SIDE_EFFECTS: swaps rings[index] and rings[index + 1]; follows countdown }
    // END_CONTRACT: ScheduleList::move_down
    /// Move a ring one row down (inward). Returns false at the bottom or for an absent index.
    pub fn move_down(&mut self, index: usize) -> bool {
        if index + 1 >= self.rings.len() {
            return false;
        }
        self.rings.swap(index, index + 1);
        match self.countdown {
            Some(selected) if selected == index => self.countdown = Some(index + 1),
            Some(selected) if selected == index + 1 => self.countdown = Some(index),
            _ => {}
        }
        true
    }

    // START_CONTRACT: ScheduleList::set_visible
    //   PURPOSE: Set local ring visibility and clear the countdown when the countdown ring is hidden.
    //   INPUTS: { self: &mut ScheduleList; index: usize; visible: bool }
    //   OUTPUTS: { bool - false for an absent index }
    //   SIDE_EFFECTS: sets rings[index].visible; hiding the countdown ring sets countdown None }
    // END_CONTRACT: ScheduleList::set_visible
    /// Show or hide one ring. Hiding the countdown ring clears the countdown;
    /// showing again does not select a countdown automatically.
    pub fn set_visible(&mut self, index: usize, visible: bool) -> bool {
        if index >= self.rings.len() {
            return false;
        }
        self.rings[index].visible = visible;
        if !visible && self.countdown == Some(index) {
            self.countdown = None;
        }
        true
    }

    // START_CONTRACT: ScheduleList::set_color
    //   PURPOSE: Change one ring's local color after validating #RRGGBB.
    //   INPUTS: { self: &mut ScheduleList; index: usize; color: &str - #RRGGBB, any hex case }
    //   OUTPUTS: { Result<(), ScheduleError> - list unchanged on error }
    //   SIDE_EFFECTS: sets rings[index].color }
    // END_CONTRACT: ScheduleList::set_color
    /// Set local ring color to a validated #RRGGBB string (case is preserved).
    pub fn set_color(&mut self, index: usize, color: &str) -> Result<(), ScheduleError> {
        if index >= self.rings.len() {
            return Err(ScheduleError::new(
                format!("rings[{index}]"),
                format!(
                    "no ring at index {index} (list has {} rings)",
                    self.rings.len()
                ),
            ));
        }
        if !is_valid_color(color) {
            return Err(ScheduleError::new(
                format!("rings[{index}].color"),
                format!("expected color #RRGGBB, got {color:?}"),
            ));
        }
        self.rings[index].color = color.to_owned();
        Ok(())
    }

    // START_CONTRACT: ScheduleList::set_thickness
    //   PURPOSE: Change one ring's local thickness within 1..=16.
    //   INPUTS: { self: &mut ScheduleList; index: usize; thickness: u8 }
    //   OUTPUTS: { Result<(), ScheduleError> - list unchanged on error }
    //   SIDE_EFFECTS: sets rings[index].thickness }
    // END_CONTRACT: ScheduleList::set_thickness
    /// Set ring thickness 1..=16 (logical pixels at D=640).
    pub fn set_thickness(&mut self, index: usize, thickness: u8) -> Result<(), ScheduleError> {
        if index >= self.rings.len() {
            return Err(ScheduleError::new(
                format!("rings[{index}]"),
                format!(
                    "no ring at index {index} (list has {} rings)",
                    self.rings.len()
                ),
            ));
        }
        if !(MIN_THICKNESS..=MAX_THICKNESS).contains(&thickness) {
            return Err(ScheduleError::new(
                format!("rings[{index}].thickness"),
                format!("thickness {thickness} is outside {MIN_THICKNESS}..={MAX_THICKNESS}"),
            ));
        }
        self.rings[index].thickness = thickness;
        Ok(())
    }

    // START_CONTRACT: ScheduleList::set_countdown
    //   PURPOSE: Select one visible ring as the countdown or clear the countdown with None.
    //   INPUTS: { self: &mut ScheduleList; index: Option<usize> - Some(i) must name a visible ring }
    //   OUTPUTS: { Result<(), ScheduleError> - list unchanged for an absent or hidden ring }
    //   SIDE_EFFECTS: sets countdown to None or Some(index) }
    // END_CONTRACT: ScheduleList::set_countdown
    /// Choose the single countdown ring (must be visible) or None.
    pub fn set_countdown(&mut self, index: Option<usize>) -> Result<(), ScheduleError> {
        match index {
            None => {
                self.countdown = None;
                Ok(())
            }
            Some(index) => {
                let Some(ring) = self.rings.get(index) else {
                    return Err(ScheduleError::new(
                        "countdown",
                        format!(
                            "ring index {index} is out of range for a list of {} rings",
                            self.rings.len()
                        ),
                    ));
                };
                if !ring.visible {
                    return Err(ScheduleError::new(
                        "countdown",
                        format!("ring {index} is hidden and cannot be the countdown"),
                    ));
                }
                self.countdown = Some(index);
                Ok(())
            }
        }
    }

    // START_CONTRACT: ScheduleList::visible_rings
    //   PURPOSE: Iterate visible rings in display order, top (outer) first.
    //   INPUTS: { self: &ScheduleList }
    //   OUTPUTS: { impl Iterator<Item = &Ring> - visible rings, list order }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleList::visible_rings
    /// Visible rings in list order: index 0 is the top and therefore outermost.
    pub fn visible_rings(&self) -> impl Iterator<Item = &Ring> {
        self.rings.iter().filter(|ring| ring.visible)
    }

    // START_CONTRACT: ScheduleList::countdown_ring
    //   PURPOSE: Resolve the countdown index to its visible ring.
    //   INPUTS: { self: &ScheduleList }
    //   OUTPUTS: { Option<&Ring> - countdown ring, or None when unset/invalid/hidden }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleList::countdown_ring
    /// The ring selected for the central countdown, if any.
    pub fn countdown_ring(&self) -> Option<&Ring> {
        let ring = self.rings.get(self.countdown?)?;
        if ring.visible {
            Some(ring)
        } else {
            None
        }
    }

    // START_CONTRACT: ScheduleList::validate
    //   PURPOSE: Re-validate stored or edited list state: ring colors, thicknesses, embedded schedules and the countdown index.
    //   INPUTS: { self: &ScheduleList }
    //   OUTPUTS: { Result<(), ScheduleError> - first violation with a rings[i] or countdown path }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleList::validate
    /// Re-validate the whole local list, including every embedded schedule.
    pub fn validate(&self) -> Result<(), ScheduleError> {
        for (index, ring) in self.rings.iter().enumerate() {
            let base = format!("rings[{index}]");
            if !is_valid_color(&ring.color) {
                return Err(ScheduleError::new(
                    format!("{base}.color"),
                    "expected color #RRGGBB",
                ));
            }
            if !(MIN_THICKNESS..=MAX_THICKNESS).contains(&ring.thickness) {
                return Err(ScheduleError::new(
                    format!("{base}.thickness"),
                    format!(
                        "thickness {} is outside {MIN_THICKNESS}..={MAX_THICKNESS}",
                        ring.thickness
                    ),
                ));
            }
            ring.schedule
                .validate()
                .map_err(|error| error.prefixed(&format!("{base}.schedule")))?;
        }
        if let Some(index) = self.countdown {
            let Some(ring) = self.rings.get(index) else {
                return Err(ScheduleError::new(
                    "countdown",
                    format!(
                        "ring index {index} is out of range for a list of {} rings",
                        self.rings.len()
                    ),
                ));
            };
            if !ring.visible {
                return Err(ScheduleError::new(
                    "countdown",
                    format!("ring {index} is hidden and cannot be the countdown"),
                ));
            }
        }
        Ok(())
    }
}

// ---- local dial week: offsets, conversion, projection and countdown -------
//
// T-002 starts here. The dial always shows the system local week: Monday 00:00
// is minute 0 and next Monday 00:00 is minute 10080. A schedule keeps its own
// fixed-offset zone for the rules. When the local zone has DST, nonexistent
// local minutes are absent and repeated local minutes are merged (union).

/// Number of local dial minutes in a week: 7 * 1440.
pub const MINUTES_PER_WEEK: u16 = 10_080;

/// A UTC-offset source for the dial's local (system) week.
///
/// offset_minutes_at(utc_minute) returns the offset east of UTC that applies
/// to the minute beginning at utc_minute. Projection samples the source and
/// binary-searches each change, so a source may change offset only once inside
/// a six-hour interval (true for Windows daylight-saving rules).
pub trait LocalOffset {
    /// Offset east of UTC, in minutes, at the given UTC minute.
    fn offset_minutes_at(&self, utc_minute: i64) -> i32;
}

impl<T: LocalOffset + ?Sized> LocalOffset for &T {
    fn offset_minutes_at(&self, utc_minute: i64) -> i32 {
        (**self).offset_minutes_at(utc_minute)
    }
}

/// A fixed offset east of UTC, without daylight saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FixedLocalOffset(pub i32);

impl LocalOffset for FixedLocalOffset {
    fn offset_minutes_at(&self, _utc_minute: i64) -> i32 {
        self.0
    }
}

/// The Windows system time zone, including its daylight-saving transitions.
///
/// Each lookup asks Windows for the local time at the supplied UTC minute, so
/// a changed system zone is honored by the next projection or conversion. A
/// failed lookup never panics: it returns the fallback offset passed to
/// SystemLocalOffset::new and sets the failure flag for a warning.
#[cfg(windows)]
#[derive(Debug)]
pub struct SystemLocalOffset {
    fallback_minutes: i32,
    failed: std::cell::Cell<bool>,
}

#[cfg(windows)]
impl SystemLocalOffset {
    /// Create with the offset (minutes east of UTC) used when a lookup fails.
    pub const fn new(fallback_minutes: i32) -> Self {
        Self {
            fallback_minutes,
            failed: std::cell::Cell::new(false),
        }
    }

    /// Create with the current Windows offset as the fallback value.
    pub fn current() -> Self {
        let (fallback_minutes, ok) = current_system_offset_minutes();
        let zone = Self::new(fallback_minutes);
        if !ok {
            zone.failed.set(true);
        }
        zone
    }

    /// Fallback offset used when a lookup fails.
    pub const fn fallback_minutes(&self) -> i32 {
        self.fallback_minutes
    }

    /// True when a lookup failed since construction or the last take_failure.
    pub fn failed(&self) -> bool {
        self.failed.get()
    }

    /// Read the failure flag for a warning and reset it.
    pub fn take_failure(&self) -> bool {
        self.failed.replace(false)
    }

    fn fail(&self) -> i32 {
        self.failed.set(true);
        self.fallback_minutes
    }
}

#[cfg(windows)]
impl Default for SystemLocalOffset {
    fn default() -> Self {
        Self::current()
    }
}

#[cfg(windows)]
impl Clone for SystemLocalOffset {
    fn clone(&self) -> Self {
        Self {
            fallback_minutes: self.fallback_minutes,
            failed: std::cell::Cell::new(self.failed.get()),
        }
    }
}

/// Current Windows offset east of UTC as a fallback value; false when the
/// time-zone API did not return a usable answer (0 is then used).
#[cfg(windows)]
fn current_system_offset_minutes() -> (i32, bool) {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    const TIME_ZONE_ID_INVALID: u32 = u32::MAX;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

    let mut info = TIME_ZONE_INFORMATION::default();
    let state = unsafe { GetTimeZoneInformation(&mut info) };
    if state == TIME_ZONE_ID_INVALID {
        return (0, false);
    }
    let bias = if state == TIME_ZONE_ID_DAYLIGHT {
        info.Bias.saturating_add(info.DaylightBias)
    } else {
        info.Bias.saturating_add(info.StandardBias)
    };
    (bias.saturating_neg(), true)
}

#[cfg(windows)]
impl LocalOffset for SystemLocalOffset {
    fn offset_minutes_at(&self, utc_minute: i64) -> i32 {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTimeEx;

        let utc_day = utc_minute.div_euclid(i64::from(MINUTES_PER_DAY));
        let (year, month, day) = civil_from_days(utc_day);
        if !(1..=9999).contains(&year) {
            return self.fail();
        }
        let utc_minute_of_day = utc_minute.rem_euclid(i64::from(MINUTES_PER_DAY));
        let utc = SYSTEMTIME {
            wYear: year as u16,
            wMonth: u16::from(month),
            wDayOfWeek: 0,
            wDay: u16::from(day),
            wHour: (utc_minute_of_day / 60) as u16,
            wMinute: (utc_minute_of_day % 60) as u16,
            wSecond: 0,
            wMilliseconds: 0,
        };
        let mut local = SYSTEMTIME::default();
        // A null time-zone pointer means the currently active dynamic time zone.
        let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) };
        if ok == 0 {
            return self.fail();
        }
        if local.wMonth > 12 || local.wDay > 31 || local.wHour >= 24 || local.wMinute >= 60 {
            return self.fail();
        }
        let Some(local_date) = Date::new(local.wYear, local.wMonth as u8, local.wDay as u8) else {
            return self.fail();
        };
        let local_minutes = i64::from(local_date.ordinal()) * i64::from(MINUTES_PER_DAY)
            + i64::from(local.wHour) * 60
            + i64::from(local.wMinute);
        match i32::try_from(local_minutes - utc_minute) {
            Ok(offset) => offset,
            Err(_) => self.fail(),
        }
    }
}

/// A local civil date and minute-of-day produced by UTC -> local conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LocalDateTime {
    /// Local civil date.
    pub date: Date,
    /// Minutes since local midnight, 0..=1439.
    pub minute_of_day: u16,
}

impl LocalDateTime {
    /// Local hour, 0..=23.
    pub const fn hour(self) -> u8 {
        (self.minute_of_day / 60) as u8
    }

    /// Local minute of hour, 0..=59.
    pub const fn minute(self) -> u8 {
        (self.minute_of_day % 60) as u8
    }

    /// Monday = 0 .. Sunday = 6, as in Date::weekday.
    pub fn weekday(self) -> u8 {
        self.date.weekday()
    }

    /// Local minute on the 0..=10079 dial week (Monday 00:00 = 0).
    pub fn minute_of_week(self) -> u16 {
        u16::from(self.date.weekday()) * MINUTES_PER_DAY + self.minute_of_day
    }

    /// Monday 00:00 of the local week containing this date.
    pub fn week_monday(self) -> Date {
        week_monday(self.date)
    }
}

// START_CONTRACT: week_monday
//   PURPOSE: Give the Monday starting the local week that contains a date.
//   INPUTS: { date: Date - any civil date }
//   OUTPUTS: { Date - the Monday of that Monday-based week }
//   SIDE_EFFECTS: none
// END_CONTRACT: week_monday
/// Monday of the local week containing a date.
pub fn week_monday(date: Date) -> Date {
    Date::from_ordinal(date.ordinal() - i32::from(date.weekday()))
        .expect("date and the Monday of its week are inside 0001..=9999")
}

// START_CONTRACT: local_datetime_at
//   PURPOSE: Convert a UTC minute into the local civil date/time of the dial zone, honoring DST.
//   INPUTS: { utc_minute: i64 - minutes since 1970-01-01T00:00Z; zone: &impl LocalOffset - local offset source }
//   OUTPUTS: { LocalDateTime - local date and minute-of-day of the same instant }
//   SIDE_EFFECTS: none
// END_CONTRACT: local_datetime_at
/// Convert one UTC minute to the local civil date/time under the supplied zone.
///
/// The result is the unique local reading of that real instant. A local
/// minute that exists twice therefore has two different UTC sources; a local
/// minute in a DST gap has none. Projection merges the former and leaves the
/// latter empty.
pub fn local_datetime_at(utc_minute: i64, zone: &impl LocalOffset) -> LocalDateTime {
    let local = utc_minute + i64::from(zone.offset_minutes_at(utc_minute));
    let ordinal = local.div_euclid(i64::from(MINUTES_PER_DAY));
    let minute_of_day = local.rem_euclid(i64::from(MINUTES_PER_DAY)) as u16;
    let date = Date::from_ordinal_i64(ordinal)
        .expect("UTC minute is outside the supported civil calendar");
    LocalDateTime { date, minute_of_day }
}

/// Why a civil day got its intervals; the order is the Engine.ruleAt precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleReason {
    /// A date lies inside an exception period (wins over holiday/workday/week).
    Exception,
    /// The date is listed as a holiday.
    Holiday,
    /// useWorkdays is true and the date is listed as a working transfer.
    Workday,
    /// The ordinary Monday-based weekday interval list.
    Ordinary,
}

impl RuleReason {
    /// Russian label used by the editor's resolve/preview result.
    pub const fn label(self) -> &'static str {
        match self {
            RuleReason::Exception => "Исключение",
            RuleReason::Holiday => "Праздник",
            RuleReason::Workday => "Рабочий перенос",
            RuleReason::Ordinary => "Обычный день",
        }
    }
}

/// The half-open intervals of one civil day in the schedule's own zone and
/// the reason they were chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayRule<'a> {
    pub intervals: &'a [Interval],
    pub reason: RuleReason,
}

/// Coverage warning for the calendar years touched by a projected local week.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CalendarWarning {
    /// Touched years not listed in calendar.years (empty for muted NONE/[]).
    pub missing_years: Vec<u16>,
    /// Touched years outside SUPPORTED_MIN_YEAR..=SUPPORTED_MAX_YEAR.
    pub out_of_range_years: Vec<u16>,
    /// Sorted list of the covered calendar years, for the message.
    pub covered_years: Vec<u16>,
}

impl CalendarWarning {
    /// True when no coverage warning is needed.
    pub fn is_empty(&self) -> bool {
        self.missing_years.is_empty() && self.out_of_range_years.is_empty()
    }

    /// The same wording as Engine.preview's warning, or None when clean.
    pub fn message(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        if !self.missing_years.is_empty() {
            let noun = if self.missing_years.len() == 1 {
                "Год"
            } else {
                "Годы"
            };
            let years = self
                .missing_years
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let covered = if self.covered_years.is_empty() {
                "покрытых лет нет".to_owned()
            } else {
                let list = self
                    .covered_years
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("покрыты: {list}")
            };
            parts.push(format!("{noun} {years} вне покрытия календаря ({covered})."));
        }
        if !self.out_of_range_years.is_empty() {
            let noun = if self.out_of_range_years.len() == 1 {
                "Год"
            } else {
                "Годы"
            };
            let years = self
                .out_of_range_years
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!(
                "{noun} {years} вне поддерживаемого диапазона 2020–2099."
            ));
        }
        Some(parts.join(" "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExceptionRule {
    from_ordinal: i32,
    to_ordinal: i32,
    intervals: Vec<Interval>,
}

/// Pre-parsed schedule lookup for the hot path.
///
/// The document's dates are already validated Date values; this view turns
/// them into civil ordinals and sorted lists once. Projection and countdown
/// then work on integers and never parse a date string or scan a week minute
/// by minute. Rebuild the view after replacing the schedule rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRules {
    time_zone_offset: i32,
    week: [Vec<Interval>; 7],
    holiday: Vec<Interval>,
    workday: Vec<Interval>,
    holiday_ordinals: Vec<i32>,
    workday_ordinals: Vec<i32>,
    exceptions: Vec<ExceptionRule>,
    years: Vec<u16>,
    use_workdays: bool,
    coverage_muted: bool,
    max_special_ordinal: Option<i32>,
}

impl ScheduleRules {
    // START_CONTRACT: ScheduleRules::new
    //   PURPOSE: Compile validated schedule dates into sorted ordinals for fast hot-path rule lookup.
    //   INPUTS: { schedule: &Schedule - validated document (from_json or validate) }
    //   OUTPUTS: { ScheduleRules - owned lookup view independent of the borrow }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleRules::new
    /// Compile all remembered dates to ordinals once.
    pub fn new(schedule: &Schedule) -> Self {
        let mut holiday_ordinals: Vec<i32> = schedule
            .calendar
            .holidays
            .iter()
            .map(|date| date.ordinal())
            .collect();
        holiday_ordinals.sort_unstable();
        holiday_ordinals.dedup();
        let mut workday_ordinals: Vec<i32> = schedule
            .calendar
            .workdays
            .iter()
            .map(|date| date.ordinal())
            .collect();
        workday_ordinals.sort_unstable();
        workday_ordinals.dedup();

        let mut exceptions: Vec<ExceptionRule> = schedule
            .exceptions
            .iter()
            .map(|period| ExceptionRule {
                from_ordinal: period.from.ordinal(),
                to_ordinal: period.to.ordinal(),
                intervals: period.intervals.clone(),
            })
            .collect();
        exceptions.sort_by_key(|period| period.from_ordinal);

        let mut years = schedule.calendar.years.clone();
        years.sort_unstable();
        years.dedup();

        let use_workdays = schedule.calendar.use_workdays;
        let mut max_special_ordinal: Option<i32> = holiday_ordinals.last().copied();
        if use_workdays {
            if let Some(&ordinal) = workday_ordinals.last() {
                max_special_ordinal =
                    Some(max_special_ordinal.map_or(ordinal, |max| max.max(ordinal)));
            }
        }
        for period in &exceptions {
            max_special_ordinal = Some(
                max_special_ordinal.map_or(period.to_ordinal, |max| max.max(period.to_ordinal)),
            );
        }

        Self {
            time_zone_offset: schedule.time_zone.offset_minutes(),
            week: schedule.week.clone(),
            holiday: schedule.holiday.clone(),
            workday: schedule.workday.clone(),
            holiday_ordinals,
            workday_ordinals,
            exceptions,
            years,
            use_workdays,
            coverage_muted: schedule.calendar.country == Country::None
                && schedule.calendar.years.is_empty(),
            max_special_ordinal,
        }
    }

    fn rule_for_ordinal(&self, ordinal: i32) -> DayRule<'_> {
        let after = self
            .exceptions
            .partition_point(|period| period.from_ordinal <= ordinal);
        if after > 0 {
            let period = &self.exceptions[after - 1];
            if ordinal <= period.to_ordinal {
                return DayRule {
                    intervals: &period.intervals,
                    reason: RuleReason::Exception,
                };
            }
        }
        if self.holiday_ordinals.binary_search(&ordinal).is_ok() {
            return DayRule {
                intervals: &self.holiday,
                reason: RuleReason::Holiday,
            };
        }
        if self.use_workdays && self.workday_ordinals.binary_search(&ordinal).is_ok() {
            return DayRule {
                intervals: &self.workday,
                reason: RuleReason::Workday,
            };
        }
        let weekday = (ordinal + 3).rem_euclid(7) as usize;
        DayRule {
            intervals: &self.week[weekday],
            reason: RuleReason::Ordinary,
        }
    }

    /// Intervals and their reason for one civil date in the schedule's zone.
    pub fn day_rule(&self, date: Date) -> DayRule<'_> {
        self.rule_for_ordinal(date.ordinal())
    }

    /// Intervals and their reason for the schedule-zone date containing a UTC minute.
    pub fn rule_at_utc_minute(&self, utc_minute: i64) -> DayRule<'_> {
        let ordinal = self.schedule_zone_ordinal(utc_minute);
        self.rule_for_ordinal(ordinal)
    }

    fn schedule_zone_ordinal(&self, utc_minute: i64) -> i32 {
        let local = utc_minute + i64::from(self.time_zone_offset);
        i32::try_from(local.div_euclid(i64::from(MINUTES_PER_DAY)))
            .expect("UTC minute is outside the supported civil calendar")
    }

    // START_CONTRACT: ScheduleRules::is_active_at_utc_minute
    //   PURPOSE: Evaluate the schedule at one real UTC minute using its own zone.
    //   INPUTS: { self: &ScheduleRules; utc_minute: i64 - minutes since the Unix epoch }
    //   OUTPUTS: { bool - true inside a half-open active interval }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleRules::is_active_at_utc_minute
    /// True when the schedule is active at this real UTC minute.
    pub fn is_active_at_utc_minute(&self, utc_minute: i64) -> bool {
        let rule = self.rule_at_utc_minute(utc_minute);
        let local = utc_minute + i64::from(self.time_zone_offset);
        let minute_of_day = local.rem_euclid(i64::from(MINUTES_PER_DAY)) as u16;
        interval_contains(rule.intervals, minute_of_day)
    }

    /// Rule reason that applies at this real UTC minute.
    pub fn reason_at_utc_minute(&self, utc_minute: i64) -> RuleReason {
        self.rule_at_utc_minute(utc_minute).reason
    }

    fn warning_for_touched_years(&self, touched_years: &[u16]) -> CalendarWarning {
        let mut missing_years = Vec::new();
        let mut out_of_range_years = Vec::new();
        for &year in touched_years {
            if !self.coverage_muted && self.years.binary_search(&year).is_err() {
                missing_years.push(year);
            }
            if !(u32::from(SUPPORTED_MIN_YEAR)..=u32::from(SUPPORTED_MAX_YEAR))
                .contains(&u32::from(year))
            {
                out_of_range_years.push(year);
            }
        }
        missing_years.sort_unstable();
        missing_years.dedup();
        out_of_range_years.sort_unstable();
        out_of_range_years.dedup();
        CalendarWarning {
            missing_years,
            out_of_range_years,
            covered_years: self.years.clone(),
        }
    }

    // START_CONTRACT: ScheduleRules::project_week
    //   PURPOSE: Project one schedule onto the shared dial week starting at a local Monday, across DST gaps and repeats.
    //   INPUTS: { self: &ScheduleRules; local_monday: Date - Monday in the dial's local zone; zone: &impl LocalOffset - local offset source }
    //   OUTPUTS: { WeekProjection - sorted merged half-open (u16, u16) segments in 0..=10080 and a CalendarWarning }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleRules::project_week
    /// Project one schedule onto the common 0..=10080 local-week dial.
    ///
    /// The local week is the set of real instants whose local civil date/time
    /// falls in [local Monday 00:00, next Monday 00:00). Intervals are mapped
    /// as real UTC spans and then to dial minutes, never by enumerating week
    /// minutes. A DST gap yields no instants and stays empty; a repeated local
    /// minute is a union of the occurrences. Touched schedule-zone years are
    /// reported in warning without inventing holidays beyond years.
    pub fn project_week(
        &self,
        local_monday: Date,
        zone: &impl LocalOffset,
    ) -> WeekProjection {
        assert_eq!(
            local_monday.weekday(),
            0,
            "project_week needs a local Monday, got {local_monday}"
        );
        let week_start = i64::from(local_monday.ordinal()) * i64::from(MINUTES_PER_DAY);
        let week_end = week_start + i64::from(MINUTES_PER_WEEK);
        let margin = 24 * 60; // all UTC offsets are within +-14 h
        let spans = offset_spans(zone, week_start - margin, week_end + margin);

        let schedule_offset = i64::from(self.time_zone_offset);
        let mut raw: Vec<(u16, u16)> = Vec::new();
        let mut touched_years: Vec<u16> = Vec::new();

        for span in spans {
            let offset = i64::from(span.offset_minutes);
            // local_minute_of_week = utc_minute + offset - week_start
            let first_utc = span.start.max(week_start - offset);
            let end_utc = span.end.min(week_end - offset);
            if first_utc >= end_utc {
                continue;
            }
            let first_schedule_day = (first_utc + schedule_offset).div_euclid(1440);
            let last_schedule_day = (end_utc - 1 + schedule_offset).div_euclid(1440);
            for day_ordinal in first_schedule_day..=last_schedule_day {
                let day_ordinal = i32::try_from(day_ordinal)
                    .expect("UTC minute is outside the supported civil calendar");
                let date = Date::from_ordinal(day_ordinal)
                    .expect("UTC minute is outside the supported civil calendar");
                touched_years.push(date.year());
                let rule = self.rule_for_ordinal(day_ordinal);
                for &[start_minute, end_minute] in rule.intervals {
                    let day_start = i64::from(day_ordinal) * 1440 - schedule_offset;
                    let interval_start = day_start + i64::from(start_minute);
                    let interval_end = day_start + i64::from(end_minute);
                    let from = interval_start.max(first_utc);
                    let to = interval_end.min(end_utc);
                    if from >= to {
                        continue;
                    }
                    let dial_from = from + offset - week_start;
                    let dial_to = to + offset - week_start;
                    debug_assert!((0..=i64::from(MINUTES_PER_WEEK)).contains(&dial_from));
                    debug_assert!((0..=i64::from(MINUTES_PER_WEEK)).contains(&dial_to));
                    raw.push((dial_from as u16, dial_to as u16));
                }
            }
        }

        raw.sort_unstable();
        let mut segments: Vec<(u16, u16)> = Vec::with_capacity(raw.len());
        for (start, end) in raw {
            if let Some(last) = segments.last_mut() {
                if start <= last.1 {
                    if end > last.1 {
                        last.1 = end;
                    }
                    continue;
                }
            }
            segments.push((start, end));
        }

        WeekProjection {
            monday: local_monday,
            segments,
            warning: self.warning_for_touched_years(&touched_years),
        }
    }

    // START_CONTRACT: ScheduleRules::next_change_utc_minute
    //   PURPOSE: Find the first strictly future real UTC minute where activity flips, searching past the visible week.
    //   INPUTS: { self: &ScheduleRules; now_utc_minute: i64 - real current UTC minute, independent of any week start }
    //   OUTPUTS: { Option<i64> - absolute UTC minute of the next flip, or None when activity never changes }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleRules::next_change_utc_minute
    /// Absolute UTC minute of the next activity flip after now_utc_minute.
    ///
    /// The search walks interval boundaries day by day (never minutes) through
    /// the last special date plus 8 days, then through one full weekly cycle.
    /// It is therefore not restricted to the projected week and reports None
    /// for an always-active or never-active schedule.
    pub fn next_change_utc_minute(&self, now_utc_minute: i64) -> Option<i64> {
        let active_now = self.is_active_at_utc_minute(now_utc_minute);
        self.find_next_change(now_utc_minute, active_now)
    }

    fn find_next_change(&self, now_utc_minute: i64, active_now: bool) -> Option<i64> {
        let offset = i64::from(self.time_zone_offset);
        let local_now = now_utc_minute + offset;
        let current_ordinal = i32::try_from(local_now.div_euclid(1440))
            .expect("UTC minute is outside the supported civil calendar");
        let weekly_horizon = current_ordinal.saturating_add(8);
        let horizon = match self.max_special_ordinal {
            Some(last) => weekly_horizon.max(last.saturating_add(8)),
            None => weekly_horizon,
        };

        let mut last_candidate: Option<i64> = None;
        for ordinal in current_ordinal..=horizon {
            let intervals = self.rule_for_ordinal(ordinal).intervals;
            let day_start = i64::from(ordinal) * 1440 - offset;
            for &[start_minute, end_minute] in intervals {
                for candidate in [
                    day_start + i64::from(start_minute),
                    day_start + i64::from(end_minute),
                ] {
                    if candidate <= now_utc_minute || Some(candidate) == last_candidate {
                        continue;
                    }
                    last_candidate = Some(candidate);
                    if self.is_active_at_utc_minute(candidate) != active_now {
                        return Some(candidate);
                    }
                }
            }
        }
        None
    }

    // START_CONTRACT: ScheduleRules::countdown
    //   PURPOSE: Report current activity and whole real minutes to the next flip at an independently supplied UTC minute.
    //   INPUTS: { self: &ScheduleRules; now_utc_minute: i64 - real current UTC minute }
    //   OUTPUTS: { Countdown - active, until (None when never), next_change_utc_minute, reason }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: ScheduleRules::countdown
    /// Countdown state at the supplied real UTC minute; not tied to the visible week.
    pub fn countdown(&self, now_utc_minute: i64) -> Countdown {
        let active = self.is_active_at_utc_minute(now_utc_minute);
        let reason = self.rule_at_utc_minute(now_utc_minute).reason;
        match self.find_next_change(now_utc_minute, active) {
            Some(next) => Countdown {
                active,
                until: Some(next - now_utc_minute),
                next_change_utc_minute: Some(next),
                reason,
            },
            None => Countdown {
                active,
                until: None,
                next_change_utc_minute: None,
                reason,
            },
        }
    }
}

/// One schedule's active minutes on the shared local-Monday dial.
///
/// segments are sorted, disjoint, merged half-open (start, end) pairs with
/// 0 <= start < end <= 10080; Monday 00:00 is 0 and next Monday 00:00 is
/// 10080. Repeated DST local minutes are one merged position; DST gaps have no
/// segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeekProjection {
    /// The local Monday that starts the shared dial week.
    pub monday: Date,
    /// Half-open local-week segments, sorted and merged.
    pub segments: Vec<(u16, u16)>,
    /// Missing and out-of-range calendar years touched by the week.
    pub warning: CalendarWarning,
}

impl WeekProjection {
    /// Total active local dial minutes (DST gaps excluded, repeats unioned).
    pub fn active_minutes(&self) -> u32 {
        self.segments
            .iter()
            .map(|&(start, end)| u32::from(end - start))
            .sum()
    }

    /// Convenience alias for the structured warning's exact editor wording.
    pub fn warning_message(&self) -> Option<String> {
        self.warning.message()
    }
}

/// Countdown state at one real UTC minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Countdown {
    /// Whether the schedule is active at the supplied UTC minute.
    pub active: bool,
    /// Whole real minutes to the next activity flip; None when it never flips.
    pub until: Option<i64>,
    /// UTC minute of that next flip, equal to now + until; None when never.
    pub next_change_utc_minute: Option<i64>,
    /// Rule reason at the supplied UTC minute in the schedule's own zone.
    pub reason: RuleReason,
}

/// Build the shared local-week projection for one schedule.
pub fn project_week(
    schedule: &Schedule,
    local_monday: Date,
    zone: &impl LocalOffset,
) -> WeekProjection {
    ScheduleRules::new(schedule).project_week(local_monday, zone)
}

/// Countdown state for one schedule at an independently supplied current UTC minute.
pub fn countdown(schedule: &Schedule, now_utc_minute: i64) -> Countdown {
    ScheduleRules::new(schedule).countdown(now_utc_minute)
}

impl ScheduleList {
    /// Project every ring on the same local week, in list order.
    ///
    /// Hidden rings are included so indexes still align with rings and
    /// countdown; the geometry layer skips them when drawing.
    pub fn week_projections(
        &self,
        local_monday: Date,
        zone: &impl LocalOffset,
    ) -> Vec<WeekProjection> {
        self.rings
            .iter()
            .map(|ring| {
                ScheduleRules::new(&ring.schedule).project_week(local_monday, zone)
            })
            .collect()
    }
}

fn interval_contains(intervals: &[Interval], minute: u16) -> bool {
    let after = intervals.partition_point(|pair| pair[0] <= minute);
    after > 0 && minute < intervals[after - 1][1]
}

const OFFSET_SAMPLE_MINUTES: i64 = 6 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OffsetSpan {
    start: i64,
    end: i64,
    offset_minutes: i32,
}

/// Split [start, end) into constant-offset UTC spans.
///
/// Sampling every six hours plus a binary search for the first changed minute
/// finds each DST transition without walking the range minute by minute.
fn offset_spans<Z: LocalOffset + ?Sized>(zone: &Z, start: i64, end: i64) -> Vec<OffsetSpan> {
    let mut spans = Vec::new();
    if start >= end {
        return spans;
    }
    let mut span_start = start;
    let mut current = zone.offset_minutes_at(start);
    let mut cursor = start;
    while cursor < end {
        let next = (cursor + OFFSET_SAMPLE_MINUTES).min(end);
        let at_next = zone.offset_minutes_at(next);
        if at_next == current {
            cursor = next;
            continue;
        }
        let mut lo = cursor + 1;
        let mut hi = next;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if zone.offset_minutes_at(mid) == current {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let transition = lo;
        spans.push(OffsetSpan {
            start: span_start,
            end: transition,
            offset_minutes: current,
        });
        span_start = transition;
        current = zone.offset_minutes_at(transition);
        cursor = transition;
    }
    if span_start < end {
        spans.push(OffsetSpan {
            start: span_start,
            end,
            offset_minutes: current,
        });
    }
    spans
}

