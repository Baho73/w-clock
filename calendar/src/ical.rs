//! Expanded iCalendar (RFC 5545) VEVENT reader for calendar-query results.
//!
//! The CalDAV REPORT always asks the server to expand recurrence sets. Any
//! recurrence property that remains in returned VEVENT data means the answer
//! was not expanded; the whole calendar is rejected instead of silently
//! losing instances. Several VEVENTs may share a UID: after expansion each
//! RECURRENCE-ID identifies one instance, and overridden instances replace the
//! instance with the same UID and RECURRENCE-ID. One REPORT may split a
//! calendar into several responses; candidates from all of its calendar-data
//! documents are merged before filtering, never across calendars.
//
// START_MODULE_CONTRACT
//   PURPOSE: Turn expanded VEVENT calendar-data into dated UTC intervals for one local week.
//   SCOPE: Line unfolding, VEVENT properties, UTC/TZID/floating/DATE time values, exceptions, filtering and ordering.
//   DEPENDS: none
//   LINKS: M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   parse_calendar_data - parse one expanded VCALENDAR for the week; reject unexpanded recurrence.
//   CalendarEvent - one dated instance: UTC interval, title, all-day dates and display flags.
//   RecurrenceId - typed RECURRENCE-ID (date or UTC moment) used to replace an instance.
// END_MODULE_MAP

use std::collections::HashMap;
use std::fmt;

use chrono::{DateTime, Days, NaiveDate, NaiveDateTime, TimeDelta, Utc};
use chrono_tz::Tz;

use crate::error::CalendarError;
use crate::week::{local_day_start, resolve_local_datetime, CalendarWeek};

/// Type of a RECURRENCE-ID value: a calendar date for all-day events or a UTC
/// moment for timed instances.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecurrenceId {
    Date(NaiveDate),
    DateTime(DateTime<Utc>),
}

impl fmt::Debug for RecurrenceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecurrenceId(<redacted>)")
    }
}

/// One dated calendar instance. `start`/`end` are the real UTC interval
/// [start, end) as expanded by the server; it may begin before the week and
/// end inside it. `all_day` instances also carry their local calendar dates
/// unchanged (only interpreted in the requested zone for the UTC boundaries).
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    /// iCalendar UID; several expanded instances may share it.
    pub uid: String,
    /// RECURRENCE-ID of this instance when the server supplied one.
    pub recurrence_id: Option<RecurrenceId>,
    /// SUMMARY, or the fallback title when SUMMARY is absent or empty.
    pub title: String,
    /// LOCATION when present and non-empty.
    pub location: Option<String>,
    /// Inclusive UTC start of the interval.
    pub start: DateTime<Utc>,
    /// Exclusive UTC end of the interval.
    pub end: DateTime<Utc>,
    /// True for DATE-valued events.
    pub all_day: bool,
    /// Local start date for all-day events (None for timed events).
    pub start_date: Option<NaiveDate>,
    /// Local exclusive end date for all-day events (None for timed events).
    pub end_date: Option<NaiveDate>,
    /// TRANSP:TRANSPARENT. Shown anyway; the flag is for presentation only.
    pub transparent: bool,
    /// STATUS:TENTATIVE. Shown anyway; the flag is for presentation only.
    pub tentative: bool,
}

impl fmt::Debug for CalendarEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Titles, UIDs, locations, dates and URLs must not reach logs.
        f.debug_struct("CalendarEvent")
            .field("uid", &"<redacted>")
            .field("recurrence_id", &"<redacted>")
            .field("title", &"<redacted>")
            .field("location", &"<redacted>")
            .field("start", &"<redacted>")
            .field("end", &"<redacted>")
            .field("all_day", &self.all_day)
            .field("transparent", &self.transparent)
            .field("tentative", &self.tentative)
            .finish()
    }
}

/// Fallback title for events without a non-empty SUMMARY.
pub const FALLBACK_TITLE: &str = "\u{0417}\u{0430}\u{043d}\u{044f}\u{0442}\u{043e}";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SlotStamp {
    Date(NaiveDate),
    DateTime(DateTime<Utc>),
}

#[derive(Clone, Copy)]
struct LocalWall {
    /// Local wall-clock value as written in the VEVENT.
    naive: NaiveDateTime,
    /// IANA zone in which that wall-clock value was interpreted.
    timezone: Tz,
}

#[derive(Clone, Copy)]
enum TimeValue {
    Date(NaiveDate),
    DateTime {
        moment: DateTime<Utc>,
        /// Present for TZID and floating values, absent for UTC values: a
        /// nominal day in UTC is always exactly 24 hours.
        wall: Option<LocalWall>,
    },
}

impl TimeValue {
    fn stamp(self) -> SlotStamp {
        match self {
            Self::Date(date) => SlotStamp::Date(date),
            Self::DateTime { moment, .. } => SlotStamp::DateTime(moment),
        }
    }
}

/// DURATION split into its nominal and exact parts (RFC 5545 3.3.6).
#[derive(Clone, Copy)]
struct ParsedDuration {
    /// Weeks and days: nominal days, added on the local wall clock for TZID
    /// and floating starts so a DST edge changes their real length.
    days: i64,
    /// Hours, minutes and seconds: always an exact, absolute duration.
    seconds: i64,
}

struct ParsedEvent {
    uid: String,
    recurrence_id: Option<RecurrenceId>,
    slot: SlotStamp,
    /// DTSTART differs from RECURRENCE-ID: an explicit moved exception.
    moved: bool,
    title: String,
    location: Option<String>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    all_day: bool,
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    transparent: bool,
    tentative: bool,
    cancelled: bool,
    declined_by_owner: bool,
    sequence: u32,
    order: usize,
}

impl ParsedEvent {
    fn into_event(self) -> CalendarEvent {
        CalendarEvent {
            uid: self.uid,
            recurrence_id: self.recurrence_id,
            title: self.title,
            location: self.location,
            start: self.start,
            end: self.end,
            all_day: self.all_day,
            start_date: self.start_date,
            end_date: self.end_date,
            transparent: self.transparent,
            tentative: self.tentative,
        }
    }
}

struct ContentLine {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl ContentLine {
    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn invalid(reason: &'static str) -> CalendarError {
    CalendarError::InvalidCalendar(reason)
}

/// Parse one expanded VCALENDAR document for `week`.
///
/// `owner_email` (the authenticated account) is used only to recognise an
/// ATTENDEE entry of that owner with PARTSTAT=DECLINED: such an instance is
/// not drawn. A missing/empty owner disables only that check.
///
/// The result is sorted by interval start and excludes cancelled, zero-length,
/// owner-declined and non-overlapping instances. Duplicate
/// (UID, RECURRENCE-ID) components are compared at their highest SEQUENCE:
/// within that sequence a cancelled or owner-declined component removes the
/// instance, an explicit move (DTSTART differs from RECURRENCE-ID) replaces an
/// un-moved original, and two different moves make the answer incomplete.
/// Among otherwise equal originals the last component in document order wins.
pub fn parse_calendar_data(
    data: &str,
    week: &CalendarWeek,
    owner_email: Option<&str>,
) -> Result<Vec<CalendarEvent>, CalendarError> {
    parse_calendar_data_documents(&[data], week, owner_email)
}

/// Parse every `calendar-data` document of one REPORT as a single result.
///
/// All documents must come from the same calendar collection. Components are
/// collected from the whole REPORT before duplicates, exceptions,
/// cancellations, owner declines and the week filter are applied, so an
/// override in one response replaces the instance from another response in
/// any response order. Never call this with documents from different
/// calendars: their UIDs are not comparable.
pub(crate) fn parse_calendar_data_documents(
    documents: &[&str],
    week: &CalendarWeek,
    owner_email: Option<&str>,
) -> Result<Vec<CalendarEvent>, CalendarError> {
    let mut parsed = Vec::new();
    let mut next_order = 0usize;
    for document in documents {
        let raw_events = parse_components(document.trim())?;
        for lines in &raw_events {
            parsed.push(parse_event(lines, week, owner_email, next_order)?);
            next_order += 1;
        }
    }

    let mut order: Vec<(String, SlotStamp)> = Vec::new();
    let mut groups: HashMap<(String, SlotStamp), Vec<ParsedEvent>> = HashMap::new();
    for event in parsed {
        let key = (event.uid.clone(), event.slot);
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(event);
    }

    let mut events = Vec::new();
    for key in order {
        let Some(group) = groups.remove(&key) else {
            continue;
        };
        // Only the highest SEQUENCE is a candidate: an older cancellation or
        // decline is superseded, so a newer active revision restores the
        // meeting.
        let top_sequence = group
            .iter()
            .map(|event| event.sequence)
            .max()
            .expect("a group was just created from one event");
        let top: Vec<ParsedEvent> = group
            .into_iter()
            .filter(|event| event.sequence == top_sequence)
            .collect();
        // Within that highest rank a cancellation or owner decline removes the
        // instance (in either response order a declined instance is not drawn).
        if top
            .iter()
            .any(|event| event.cancelled || event.declined_by_owner)
        {
            continue;
        }
        // At the same rank an explicit move (DTSTART differs from
        // RECURRENCE-ID) replaces the un-moved original regardless of the
        // order in which the resources arrived. Two different moves at that
        // rank cannot be resolved and make the whole answer incomplete.
        let candidates: Vec<ParsedEvent> = if top.iter().any(|event| event.moved) {
            let moves: Vec<ParsedEvent> = top
                .into_iter()
                .filter(|event| event.moved)
                .collect();
            let first = &moves[0];
            if moves.iter().skip(1).any(|other| !same_move(first, other)) {
                return Err(CalendarError::IncompleteResponse(
                    "conflicting recurrence overrides",
                ));
            }
            moves
        } else {
            top
        };
        // Identical candidates (or un-moved originals) fall back to document
        // order, so a later expanded copy still replaces the earlier one.
        let winner = candidates
            .into_iter()
            .max_by_key(|event| event.order)
            .expect("a group was just created from one event");
        if winner.end <= winner.start {
            continue;
        }
        if winner.start < week.end_utc() && winner.end > week.start_utc() {
            events.push(winner.into_event());
        }
    }
    events.sort_by(|left, right| {
        left.start
            .cmp(&right.start)
            .then(left.end.cmp(&right.end))
            .then(left.uid.cmp(&right.uid))
            .then(left.title.cmp(&right.title))
    });
    Ok(events)
}

/// True when two moved candidates describe the same resulting interval.
/// Metadata may differ without making the destination contradictory.
fn same_move(left: &ParsedEvent, right: &ParsedEvent) -> bool {
    left.start == right.start
        && left.end == right.end
        && left.all_day == right.all_day
        && left.start_date == right.start_date
        && left.end_date == right.end_date
}

fn unfold(data: &str) -> Result<Vec<String>, CalendarError> {
    let data = data.strip_prefix('\u{feff}').unwrap_or(data);
    let mut lines: Vec<String> = Vec::new();
    for raw in data.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() {
            continue;
        }
        let continuation = line
            .strip_prefix(' ')
            .or_else(|| line.strip_prefix('\t'));
        if let Some(rest) = continuation {
            let Some(previous) = lines.last_mut() else {
                return Err(invalid("folded first line"));
            };
            previous.push_str(rest);
        } else {
            lines.push(line.to_owned());
        }
    }
    Ok(lines)
}

fn split_once_outside_quotes(text: &str, delimiter: char) -> Option<(&str, &str)> {
    let mut quoted = false;
    for (index, ch) in text.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == delimiter && !quoted {
            let rest = &text[index + ch.len_utf8()..];
            return Some((&text[..index], rest));
        }
    }
    None
}

fn split_outside_quotes(text: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == delimiter && !quoted {
            parts.push(&text[start..index]);
            start = index + ch.len_utf8();
        }
    }
    parts.push(&text[start..]);
    parts
}

fn unquote_param(value: &str) -> String {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        value[1..value.len() - 1].to_owned()
    } else {
        value.to_owned()
    }
}

fn parse_content_line(text: &str) -> Result<ContentLine, CalendarError> {
    let (head, value) =
        split_once_outside_quotes(text, ':').ok_or(invalid("content line without colon"))?;
    let mut pieces = split_outside_quotes(head, ';').into_iter();
    let name = pieces.next().unwrap_or("").trim().to_ascii_uppercase();
    if name.is_empty() {
        return Err(invalid("empty property name"));
    }
    let mut params = Vec::new();
    for piece in pieces {
        let (key, raw_value) =
            piece.split_once('=').ok_or(invalid("malformed property parameter"))?;
        let key = key.trim().to_ascii_uppercase();
        if key.is_empty() {
            return Err(invalid("empty property parameter"));
        }
        params.push((key, unquote_param(raw_value.trim())));
    }
    Ok(ContentLine {
        name,
        params,
        value: value.to_owned(),
    })
}

fn parse_components(data: &str) -> Result<Vec<Vec<ContentLine>>, CalendarError> {
    let unfolded = unfold(data)?;
    let mut stack: Vec<String> = Vec::new();
    let mut events: Vec<Vec<ContentLine>> = Vec::new();
    let mut current: Option<Vec<ContentLine>> = None;
    let mut saw_calendar = false;
    let mut calendar_closed = false;

    for text in &unfolded {
        let line = parse_content_line(text)?;
        if line.name == "BEGIN" {
            let component = line.value.trim().to_ascii_uppercase();
            if component.is_empty() {
                return Err(invalid("empty component name"));
            }
            if stack.is_empty() {
                if saw_calendar {
                    return Err(invalid("multiple VCALENDAR components"));
                }
                if component != "VCALENDAR" {
                    return Err(invalid("calendar data does not start with VCALENDAR"));
                }
                saw_calendar = true;
            } else if stack.len() == 1 && component == "VEVENT" {
                current = Some(Vec::new());
            }
            stack.push(component);
        } else if line.name == "END" {
            let component = line.value.trim().to_ascii_uppercase();
            let Some(opened) = stack.pop() else {
                return Err(invalid("unbalanced END"));
            };
            if opened != component {
                return Err(invalid("mismatched END"));
            }
            if stack.len() == 1 && component == "VEVENT" {
                let Some(event) = current.take() else {
                    return Err(invalid("unbalanced VEVENT"));
                };
                events.push(event);
            }
            if stack.is_empty() {
                calendar_closed = true;
            }
        } else if stack.is_empty() {
            return Err(invalid("property outside VCALENDAR"));
        } else if stack.len() == 2 && stack[0] == "VCALENDAR" && stack[1] == "VEVENT" {
            if let Some(event) = current.as_mut() {
                event.push(line);
            }
        }
    }

    if !stack.is_empty() || !saw_calendar || !calendar_closed {
        return Err(invalid("unterminated calendar data"));
    }
    Ok(events)
}

fn is_date_token(value: &str) -> bool {
    value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_time_value(line: &ContentLine, week: &CalendarWeek) -> Result<TimeValue, CalendarError> {
    let value = line.value.trim();
    let declares_date = line
        .param("VALUE")
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("DATE"));
    if declares_date || is_date_token(value) {
        if !is_date_token(value) {
            return Err(invalid("invalid DATE value"));
        }
        let date = NaiveDate::parse_from_str(value, "%Y%m%d")
            .map_err(|_| invalid("invalid DATE value"))?;
        return Ok(TimeValue::Date(date));
    }

    let upper = value.to_ascii_uppercase();
    let (core, is_utc) = match upper.strip_suffix('Z') {
        Some(core) => (core, true),
        None => (upper.as_str(), false),
    };
    if core.len() != 15 || core.as_bytes().get(8) != Some(&b'T') {
        return Err(invalid("invalid DATE-TIME value"));
    }
    let naive = NaiveDateTime::parse_from_str(core, "%Y%m%dT%H%M%S")
        .map_err(|_| invalid("invalid DATE-TIME value"))?;
    if is_utc {
        if line.param("TZID").is_some() {
            return Err(invalid("TZID on a UTC value"));
        }
        return Ok(TimeValue::DateTime {
            moment: DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc),
            wall: None,
        });
    }
    let timezone = match line.param("TZID").map(str::trim).filter(|id| !id.is_empty()) {
        Some(tzid) => tzid
            .parse::<Tz>()
            .map_err(|_| invalid("unknown TZID"))?,
        None => week.timezone(),
    };
    let moment = resolve_local_datetime(naive, timezone)?;
    Ok(TimeValue::DateTime {
        moment,
        wall: Some(LocalWall { naive, timezone }),
    })
}

fn add_duration_part(field: &mut i64, value: i64, multiplier: i64) -> Result<(), CalendarError> {
    let scaled = value
        .checked_mul(multiplier)
        .ok_or(invalid("DURATION is out of range"))?;
    *field = field
        .checked_add(scaled)
        .ok_or(invalid("DURATION is out of range"))?;
    Ok(())
}

fn parse_duration(value: &str) -> Result<ParsedDuration, CalendarError> {
    let text = value.trim();
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes[0] != b'P' {
        return Err(invalid("invalid DURATION"));
    }
    let mut index = 1usize;
    let mut in_time = false;
    let mut saw_time_part = false;
    let mut parts = 0usize;
    let mut duration = ParsedDuration {
        days: 0,
        seconds: 0,
    };
    while index < bytes.len() {
        if bytes[index] == b'T' {
            if in_time {
                return Err(invalid("invalid DURATION"));
            }
            in_time = true;
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if start == index || index >= bytes.len() {
            return Err(invalid("invalid DURATION"));
        }
        let number: i64 = text[start..index]
            .parse()
            .map_err(|_| invalid("invalid DURATION"))?;
        let unit = bytes[index].to_ascii_uppercase();
        index += 1;
        match (in_time, unit) {
            (false, b'W') => add_duration_part(&mut duration.days, number, 7)?,
            (false, b'D') => add_duration_part(&mut duration.days, number, 1)?,
            (true, b'H') => add_duration_part(&mut duration.seconds, number, 60 * 60)?,
            (true, b'M') => add_duration_part(&mut duration.seconds, number, 60)?,
            (true, b'S') => add_duration_part(&mut duration.seconds, number, 1)?,
            _ => return Err(invalid("invalid DURATION")),
        }
        parts += 1;
        if in_time {
            saw_time_part = true;
        }
    }
    if parts == 0 || (in_time && !saw_time_part) {
        return Err(invalid("invalid DURATION"));
    }
    Ok(duration)
}

fn add_exact_seconds(moment: DateTime<Utc>, seconds: i64) -> Result<DateTime<Utc>, CalendarError> {
    let delta = TimeDelta::try_seconds(seconds).ok_or(invalid("DURATION is out of range"))?;
    moment
        .checked_add_signed(delta)
        .ok_or(invalid("event end is out of range"))
}

/// Apply DURATION to a timed DTSTART.
///
/// RFC 5545 3.3.6 separates nominal days/weeks from exact hours/minutes/seconds.
/// For TZID and floating values a day is added on the local wall clock, so
/// `P1D` across a DST change can be 23 or 25 real hours while `PT24H` is always
/// exactly 86400 seconds. UTC has no DST and therefore treats both alike.
fn add_duration(
    start: TimeValue,
    duration: ParsedDuration,
) -> Result<DateTime<Utc>, CalendarError> {
    let TimeValue::DateTime { moment, wall } = start else {
        return Err(invalid("invalid DURATION"));
    };
    if let Some(wall) = wall {
        if duration.days != 0 {
            let days = u64::try_from(duration.days).map_err(|_| invalid("invalid DURATION"))?;
            let target = wall
                .naive
                .checked_add_days(Days::new(days))
                .ok_or(invalid("event end is out of range"))?;
            let after_days = resolve_local_datetime(target, wall.timezone)?;
            return add_exact_seconds(after_days, duration.seconds);
        }
        return add_exact_seconds(moment, duration.seconds);
    }
    let total = duration
        .days
        .checked_mul(24 * 60 * 60)
        .and_then(|seconds| seconds.checked_add(duration.seconds))
        .ok_or(invalid("DURATION is out of range"))?;
    add_exact_seconds(moment, total)
}

fn unescape_text(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') | Some('N') => output.push('\n'),
                Some(',') => output.push(','),
                Some(';') => output.push(';'),
                Some('\\') => output.push('\\'),
                Some(other) => output.push(other),
                None => output.push('\\'),
            }
        } else {
            output.push(ch);
        }
    }
    output
}

fn attendee_address(value: &str) -> Option<&str> {
    let value = value.trim();
    let prefix = value.get(..7)?;
    if prefix.eq_ignore_ascii_case("mailto:") {
        Some(value[7..].trim())
    } else {
        None
    }
}

fn is_owner_declined(line: &ContentLine, owner_email: &str) -> bool {
    let Some(address) = attendee_address(&line.value) else {
        return false;
    };
    if !address.eq_ignore_ascii_case(owner_email.trim()) {
        return false;
    }
    line.param("PARTSTAT")
        .is_some_and(|partstat| partstat.trim().eq_ignore_ascii_case("DECLINED"))
}

fn parse_event(
    lines: &[ContentLine],
    week: &CalendarWeek,
    owner_email: Option<&str>,
    order: usize,
) -> Result<ParsedEvent, CalendarError> {
    let mut uid: Option<String> = None;
    let mut dtstart: Option<TimeValue> = None;
    let mut dtend: Option<TimeValue> = None;
    let mut duration: Option<ParsedDuration> = None;
    let mut recurrence: Option<TimeValue> = None;
    let mut summary: Option<String> = None;
    let mut location: Option<String> = None;
    let mut status: Option<String> = None;
    let mut transp: Option<String> = None;
    let mut sequence: u32 = 0;
    let mut declined_by_owner = false;

    for line in lines {
        match line.name.as_str() {
            "RRULE" | "RDATE" | "EXRULE" | "EXDATE" => {
                return Err(invalid("recurrence properties remain after expand"));
            }
            "UID" => {
                if uid.is_none() {
                    uid = Some(line.value.trim().to_owned());
                }
            }
            "DTSTART" => dtstart = Some(parse_time_value(line, week)?),
            "DTEND" => dtend = Some(parse_time_value(line, week)?),
            "DURATION" => duration = Some(parse_duration(&line.value)?),
            "RECURRENCE-ID" => {
                if line
                    .param("RANGE")
                    .is_some_and(|range| !range.trim().is_empty())
                {
                    return Err(invalid("RECURRENCE-ID RANGE is not supported"));
                }
                recurrence = Some(parse_time_value(line, week)?);
            }
            "SUMMARY" => summary = Some(unescape_text(&line.value)),
            "LOCATION" => location = Some(unescape_text(&line.value)),
            "STATUS" => status = Some(line.value.trim().to_ascii_uppercase()),
            "TRANSP" => transp = Some(line.value.trim().to_ascii_uppercase()),
            "SEQUENCE" => sequence = line.value.trim().parse::<u32>().unwrap_or(0),
            "ATTENDEE" => {
                if let Some(owner) = owner_email {
                    if is_owner_declined(line, owner) {
                        declined_by_owner = true;
                    }
                }
            }
            _ => {}
        }
    }

    let uid = uid
        .filter(|value| !value.is_empty())
        .ok_or(invalid("missing UID"))?;
    let dtstart = dtstart.ok_or(invalid("missing DTSTART"))?;
    let title = summary
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| FALLBACK_TITLE.to_owned());
    let location = location
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());

    let (start, end, all_day, start_date, end_date) = match dtstart {
        TimeValue::Date(first_date) => {
            let last_date = match dtend {
                Some(TimeValue::Date(date)) => date,
                Some(TimeValue::DateTime { .. }) => {
                    return Err(invalid("DTEND type does not match DTSTART"));
                }
                None => match duration {
                    Some(duration) => {
                        if duration.seconds % (24 * 60 * 60) != 0 {
                            return Err(invalid("invalid all-day DURATION"));
                        }
                        let extra_days = duration.seconds / (24 * 60 * 60);
                        let days = duration
                            .days
                            .checked_add(extra_days)
                            .ok_or(invalid("all-day end date is out of range"))?;
                        let days = u64::try_from(days)
                            .map_err(|_| invalid("invalid all-day DURATION"))?;
                        first_date
                            .checked_add_days(Days::new(days))
                            .ok_or(invalid("all-day end date is out of range"))?
                    }
                    None => first_date
                        .checked_add_days(Days::new(1))
                        .ok_or(invalid("all-day end date is out of range"))?,
                },
            };
            if last_date < first_date {
                return Err(invalid("event ends before it starts"));
            }
            let start = local_day_start(first_date, week.timezone())?;
            let end = local_day_start(last_date, week.timezone())?;
            (start, end, true, Some(first_date), Some(last_date))
        }
        TimeValue::DateTime { moment: first_moment, wall } => {
            let last_moment = match dtend {
                Some(TimeValue::DateTime { moment, .. }) => moment,
                Some(TimeValue::Date(_)) => {
                    return Err(invalid("DTEND type does not match DTSTART"));
                }
                None => match duration {
                    Some(duration) => add_duration(
                        TimeValue::DateTime {
                            moment: first_moment,
                            wall,
                        },
                        duration,
                    )?,
                    None => first_moment,
                },
            };
            if last_moment < first_moment {
                return Err(invalid("event ends before it starts"));
            }
            (first_moment, last_moment, false, None, None)
        }
    };

    let recurrence_id = recurrence.map(|value| match value {
        TimeValue::Date(date) => RecurrenceId::Date(date),
        TimeValue::DateTime { moment, .. } => RecurrenceId::DateTime(moment),
    });
    let start_stamp = dtstart.stamp();
    let slot = recurrence.map(TimeValue::stamp).unwrap_or(start_stamp);
    let moved = recurrence.is_some() && slot != start_stamp;

    Ok(ParsedEvent {
        uid,
        recurrence_id,
        slot,
        moved,
        title,
        location,
        start,
        end,
        all_day,
        start_date,
        end_date,
        transparent: transp.as_deref() == Some("TRANSPARENT"),
        tentative: status.as_deref() == Some("TENTATIVE"),
        cancelled: status.as_deref() == Some("CANCELLED"),
        declined_by_owner,
        sequence,
        order,
    })
}
