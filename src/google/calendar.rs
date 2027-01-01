//! T-003: read-only Google Calendar API v3 reader for one local week.
//!
//! All HTTP goes through a caller-supplied `GoogleHttpTransport`; nothing here
//! opens a socket, uses a clock or changes stored state. Every page of
//! calendarList (with `showHidden=true`) and every page of expanded events
//! (`singleEvents=true`, `showDeleted=true`) is read. Event identity is the
//! Google event `id`; `iCalUID` is ignored. A cancelled id wins over a dated
//! instance in any page order.

// START_MODULE_CONTRACT
//   PURPOSE: Read the complete Google calendarList and the complete expanded Google event list of one verified local week through the replaceable GoogleHttpTransport.
//   SCOPE: Fixed-host URLs, safe opaque-id/pageToken encoding, strict bounded list pagination, strict item shape validation, Date/dateTime conversion, week overlap, event-id keying and cancellation precedence, HTTP failure classification with Retry-After. No OAuth refresh, storage, UI, sync decisions or network transport implementation.
//   DEPENDS: M-GOOGLE (GoogleHttpTransport), M-CALENDAR-SYNC (GoogleCalendarId, GoogleEventId, GoogleDatedInstance, GoogleInstanceTime), M-CALENDAR (CalendarWeek)
//   LINKS: M-GOOGLE, V-M-GOOGLE
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   GoogleCalendarReader - list_calendars() and list_events() over GoogleHttpTransport, all pages, bounded and classified.
//   GoogleCalendarLimits - max_pages / max_items / max_response_bytes / max_page_token_bytes bounds for one list read.
//   GoogleCalendar - calendarList entry: id, display name, hidden, selected, access_role, primary, deleted, time_zone; an explicit freeBusyReader role cannot read events.
//   GoogleAccessRole - freeBusyReader / reader / writer / owner / unknown; can_read_events() covers the three event-reading roles.
//   GoogleCalendarError - classified failure: 401 Unauthorized, 403 QuotaExceeded vs AccessLost vs Forbidden, 404 NotFound, 429 RateLimited, 5xx Server, plus transport, shape, size and pagination failures.
//   GoogleRetryAfter - Retry-After as delay-seconds or HTTP-date with delay_from(now).
//   GoogleCalendarReader::list_calendars - every calendarList page (showHidden=true); required items, explicit [] is success.
//   GoogleCalendarReader::list_events - every events.list page for a week (singleEvents=true, showDeleted=true, RFC3339 timeMin/timeMax, timeZone); returns event-id-keyed GoogleDatedInstance values overlapping the half-open week.
// END_MODULE_MAP

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, SecondsFormat, Utc};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use url::Url;
use w_clock_calendar::CalendarWeek;

use super::http::{GoogleHttpError, GoogleHttpRequest, GoogleHttpResponse, GoogleHttpTransport};
use crate::calendar_sync::coordinator::{GoogleDatedInstance, GoogleInstanceTime};
use crate::calendar_sync::identity::{GoogleCalendarId, GoogleEventId};

const GOOGLE_API_ORIGIN: &str = "https://www.googleapis.com";
const CALENDAR_LIST_PATH: &str = "/calendar/v3/users/me/calendarList";
const EVENTS_PATH_PREFIX: &str = "/calendar/v3/calendars/";
const CALENDAR_LIST_MAX_RESULTS: &str = "250";
const EVENTS_MAX_RESULTS: &str = "350";
const CALENDAR_LIST_FIELDS: &str =
    "nextPageToken,items(id,summary,summaryOverride,accessRole,hidden,selected,primary,deleted,timeZone)";
const EVENTS_FIELDS: &str =
    "nextPageToken,items(id,status,summary,location,start,end,transparency)";

/// Access role of a calendarList entry. `FreeBusyReader` is kept as its own
/// value and never counts as permission to read event details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleAccessRole {
    FreeBusyReader,
    Reader,
    Writer,
    Owner,
    Unknown,
}

impl GoogleAccessRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FreeBusyReader => "freeBusyReader",
            Self::Reader => "reader",
            Self::Writer => "writer",
            Self::Owner => "owner",
            Self::Unknown => "unknown",
        }
    }

    /// Only reader/writer/owner may call events.list successfully.
    pub const fn can_read_events(self) -> bool {
        matches!(self, Self::Reader | Self::Writer | Self::Owner)
    }

    fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("freeBusyReader") => Self::FreeBusyReader,
            Some("reader") => Self::Reader,
            Some("writer") => Self::Writer,
            Some("owner") => Self::Owner,
            _ => Self::Unknown,
        }
    }
}

/// One calendarList entry. Hidden entries are kept: Google's user-hidden flag
/// is data, not a reason to drop the calendar. Selection is W-Clock's later
/// concern; `selected`/`hidden` here are Google's raw list flags.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleCalendar {
    pub id: GoogleCalendarId,
    /// `summaryOverride` when present, otherwise `summary`.
    pub display_name: Option<String>,
    pub access_role: GoogleAccessRole,
    pub hidden: bool,
    pub selected: bool,
    pub primary: bool,
    pub deleted: bool,
    pub time_zone: Option<String>,
}

impl GoogleCalendar {
    /// A deleted entry or freeBusyReader cannot provide event details.
    pub fn can_read_events(&self) -> bool {
        !self.deleted && self.access_role.can_read_events()
    }
}

impl fmt::Debug for GoogleCalendar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleCalendar")
            .field("id", &self.id)
            .field("display_name", &self.display_name.as_ref().map(|_| "<redacted>"))
            .field("access_role", &self.access_role)
            .field("hidden", &self.hidden)
            .field("selected", &self.selected)
            .field("primary", &self.primary)
            .field("deleted", &self.deleted)
            .field("time_zone", &self.time_zone.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// `Retry-After` in the two forms RFC 9110 allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleRetryAfter {
    /// delay-seconds
    Seconds(u64),
    /// HTTP-date
    At(DateTime<Utc>),
}

impl GoogleRetryAfter {
    /// Server-requested delay at `now`; a past date or zero means no delay.
    pub fn delay_from(self, now: DateTime<Utc>) -> Duration {
        match self {
            Self::Seconds(seconds) => Duration::from_secs(seconds),
            Self::At(at) => (at - now).to_std().unwrap_or(Duration::ZERO),
        }
    }
}

/// Bounds of one complete list read (all its pages).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoogleCalendarLimits {
    pub max_pages: usize,
    pub max_items: usize,
    pub max_response_bytes: usize,
    pub max_page_token_bytes: usize,
}

impl Default for GoogleCalendarLimits {
    fn default() -> Self {
        Self {
            max_pages: 32,
            max_items: 10_000,
            max_response_bytes: 1024 * 1024,
            max_page_token_bytes: 4096,
        }
    }
}

/// Classified Calendar API failure. No server body, URL, token or calendar id
/// is carried; the Display text is content-free.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleCalendarError {
    /// Transport-level failure (timeout, TLS, protocol, response cap).
    Transport(GoogleHttpError),
    /// HTTP 401: access token rejected; T-005 may refresh and retry once.
    Unauthorized,
    /// The loaded OAuth client does not match the stored token binding: no
    /// request was sent, sign in again.
    ClientBinding,
    /// The OAuth client settings or transport cannot be loaded right now: no
    /// request was sent, nothing is lost, retry after the settings are back.
    ConfigurationUnavailable,
    /// HTTP 403 with a quota/rate reason (e.g. rateLimitExceeded, quotaExceeded,
    /// dailyLimitExceeded, userRateLimitExceeded) or RESOURCE_EXHAUSTED.
    QuotaExceeded { retry_after: Option<GoogleRetryAfter> },
    /// HTTP 403 with a permission reason (forbidden, insufficientPermissions,
    /// domainPublicAccessDenied, authError) or PERMISSION_DENIED without a
    /// quota signal. This is the confirmed access-loss branch.
    AccessLost,
    /// Another HTTP 403 (for example an unparseable body or accessNotConfigured):
    /// not a quota and not a confirmed access loss.
    Forbidden,
    /// HTTP 404: the calendar/event list no longer exists.
    NotFound,
    /// HTTP 429: retry after the optional server delay.
    RateLimited { retry_after: Option<GoogleRetryAfter> },
    /// Any HTTP 5xx: transient server failure.
    Server { status: u16, retry_after: Option<GoogleRetryAfter> },
    /// Any other non-success HTTP status (including 206 Partial Content: only
    /// 200 is accepted as a complete page).
    UnexpectedStatus(u16),
    /// A successful (200) body did not have the required Calendar API shape (including a
    /// list page without `items`, a missing event id/date, bad RFC3339/date,
    /// an empty or oversized page token, or end before start).
    MalformedResponse,
    /// A response body exceeded the configured bound.
    ResponseTooLarge { limit: usize },
    TooManyPages { limit: usize },
    TooManyItems { limit: usize },
    /// nextPageToken repeated; the reader stopped instead of looping.
    PaginationCycle,
    /// The same calendarId appeared more than once across calendarList pages
    /// (including with conflicting access roles); no duplicate layer is emitted.
    DuplicateCalendarId,
    /// Empty/non-visible access token or invalid reader limits.
    InvalidRequest,
    /// A calendar id that cannot be one safe URL path segment (exactly "." or "..").
    InvalidCalendarId,
}

impl GoogleCalendarError {
    /// Retry-After of the statuses that may carry it (403 quota, 429, 5xx).
    pub fn retry_after(&self) -> Option<GoogleRetryAfter> {
        match self {
            Self::QuotaExceeded { retry_after }
            | Self::RateLimited { retry_after }
            | Self::Server { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

impl fmt::Display for GoogleCalendarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(f, "Google transport error: {error}"),
            Self::Unauthorized => f.write_str("Google access token was rejected (401)"),
            Self::ClientBinding => {
                f.write_str("Google token belongs to another OAuth client; sign in again")
            }
            Self::ConfigurationUnavailable => {
                f.write_str("Google OAuth client settings are unavailable")
            }
            Self::QuotaExceeded { .. } => f.write_str("Google Calendar quota exceeded (403)"),
            Self::AccessLost => f.write_str("Google Calendar access lost (403)"),
            Self::Forbidden => f.write_str("Google Calendar request forbidden (403)"),
            Self::NotFound => f.write_str("Google Calendar resource not found (404)"),
            Self::RateLimited { .. } => f.write_str("Google Calendar rate limited (429)"),
            Self::Server { status, .. } => write!(f, "Google Calendar server error ({status})"),
            Self::UnexpectedStatus(status) => write!(f, "Google Calendar unexpected status ({status})"),
            Self::MalformedResponse => f.write_str("Google Calendar response has an invalid shape"),
            Self::ResponseTooLarge { limit } => write!(f, "Google response exceeds the {limit}-byte bound"),
            Self::TooManyPages { limit } => write!(f, "Google pagination exceeds {limit} pages"),
            Self::TooManyItems { limit } => write!(f, "Google list exceeds {limit} items"),
            Self::PaginationCycle => f.write_str("Google pagination repeated a page token"),
            Self::DuplicateCalendarId => f.write_str("Google calendarList repeated a calendar id"),
            Self::InvalidRequest => f.write_str("invalid Google Calendar request"),
            Self::InvalidCalendarId => f.write_str("Google calendar id cannot be one safe URL path segment"),
        }
    }
}

impl std::error::Error for GoogleCalendarError {}

impl From<GoogleHttpError> for GoogleCalendarError {
    fn from(error: GoogleHttpError) -> Self {
        Self::Transport(error)
    }
}

/// Reader bound to a transport (the fake in tests, HTTPS in production).
pub struct GoogleCalendarReader {
    transport: Arc<dyn GoogleHttpTransport>,
    limits: GoogleCalendarLimits,
}

impl GoogleCalendarReader {
    pub fn new(transport: Arc<dyn GoogleHttpTransport>) -> Self {
        Self {
            transport,
            limits: GoogleCalendarLimits::default(),
        }
    }

    pub fn with_limits(
        transport: Arc<dyn GoogleHttpTransport>,
        limits: GoogleCalendarLimits,
    ) -> Result<Self, GoogleCalendarError> {
        if limits.max_pages == 0
            || limits.max_items == 0
            || limits.max_response_bytes == 0
            || limits.max_page_token_bytes == 0
        {
            return Err(GoogleCalendarError::InvalidRequest);
        }
        Ok(Self { transport, limits })
    }

    pub fn limits(&self) -> &GoogleCalendarLimits {
        &self.limits
    }

    /// Read every page of calendarList. `showHidden=true` keeps calendars the
    /// user hid in Google; freeBusyReader entries stay identifiable. Every page
    /// must contain `items`; an explicit empty array is valid and so is a page
    /// with `nextPageToken`, which is always followed. Only the fields used by
    /// `GoogleCalendar` are requested, and a repeated calendarId is rejected.
    pub fn list_calendars(
        &self,
        access_token: &str,
    ) -> Result<Vec<GoogleCalendar>, GoogleCalendarError> {
        let raw = self.read_pages(access_token, |token| calendar_list_url(token))?;
        let mut seen: BTreeSet<GoogleCalendarId> = BTreeSet::new();
        let mut calendars = Vec::with_capacity(raw.len());
        for raw_calendar in raw {
            let calendar = convert_calendar(raw_calendar)?;
            if !seen.insert(calendar.id.clone()) {
                return Err(GoogleCalendarError::DuplicateCalendarId);
            }
            calendars.push(calendar);
        }
        Ok(calendars)
    }

    /// Read every page of the expanded events of one week. The request uses
    /// `singleEvents=true`, `showDeleted=true`, RFC3339 `timeMin`/`timeMax`
    /// (the verified UTC week boundaries), the week time zone and safe tokens.
    /// Only the fields needed for `GoogleDatedInstance` are requested, in
    /// moderately sized pages (350 items, within the 32-page default bound).
    /// The result contains only instances overlapping the half-open week,
    /// keyed and ordered by `event.id`; a cancelled id wins in any page order.
    pub fn list_events(
        &self,
        access_token: &str,
        calendar_id: &GoogleCalendarId,
        week: CalendarWeek,
    ) -> Result<Vec<GoogleDatedInstance>, GoogleCalendarError> {
        let raw = self.read_pages(access_token, |token| events_url(calendar_id, week, token))?;
        let monday = week.monday();
        let next_monday = monday
            .checked_add_days(Days::new(7))
            .ok_or(GoogleCalendarError::InvalidRequest)?;
        let week_start = week.start_utc();
        let week_end = week.end_utc();
        let mut cancelled: BTreeSet<GoogleEventId> = BTreeSet::new();
        let mut instances: BTreeMap<GoogleEventId, GoogleDatedInstance> = BTreeMap::new();
        for raw_event in raw {
            match convert_event(raw_event)? {
                EventItem::Cancelled(id) => {
                    cancelled.insert(id);
                }
                EventItem::Instance(instance) => {
                    if overlaps_week(&instance, week_start, week_end, monday, next_monday) {
                        instances.entry(instance.event_id.clone()).or_insert(instance);
                    }
                }
            }
        }
        for id in &cancelled {
            instances.remove(id);
        }
        Ok(instances.into_values().collect())
    }

    fn read_pages<T: DeserializeOwned>(
        &self,
        access_token: &str,
        mut page_url: impl FnMut(Option<&str>) -> Result<Url, GoogleCalendarError>,
    ) -> Result<Vec<T>, GoogleCalendarError> {
        validate_access_token(access_token)?;
        let mut items: Vec<T> = Vec::new();
        let mut page_token: Option<String> = None;
        let mut used_tokens: BTreeSet<String> = BTreeSet::new();
        let mut pages = 0usize;
        loop {
            pages += 1;
            if pages > self.limits.max_pages {
                return Err(GoogleCalendarError::TooManyPages { limit: self.limits.max_pages });
            }
            let url = page_url(page_token.as_deref())?;
            let request = GoogleHttpRequest::get(url)
                .with_header("Authorization", format!("Bearer {access_token}"))
                .with_header("Accept", "application/json");
            let response = self
                .transport
                .send(&request)
                .map_err(GoogleCalendarError::Transport)?;
            self.check_status(&response)?;
            let page: ListPage<T> =
                serde_json::from_slice(&response.body).map_err(|_| GoogleCalendarError::MalformedResponse)?;
            let Some(page_items) = page.items else {
                return Err(GoogleCalendarError::MalformedResponse);
            };
            let total = items
                .len()
                .checked_add(page_items.len())
                .ok_or(GoogleCalendarError::TooManyItems { limit: self.limits.max_items })?;
            if total > self.limits.max_items {
                return Err(GoogleCalendarError::TooManyItems { limit: self.limits.max_items });
            }
            items.extend(page_items);
            match page.next_page_token {
                None => break,
                Some(token) => {
                    if token.is_empty() || token.len() > self.limits.max_page_token_bytes {
                        return Err(GoogleCalendarError::MalformedResponse);
                    }
                    if !used_tokens.insert(token.clone()) {
                        return Err(GoogleCalendarError::PaginationCycle);
                    }
                    page_token = Some(token);
                }
            }
        }
        Ok(items)
    }

    fn check_status(&self, response: &GoogleHttpResponse) -> Result<(), GoogleCalendarError> {
        if response.body.len() > self.limits.max_response_bytes {
            return Err(GoogleCalendarError::ResponseTooLarge { limit: self.limits.max_response_bytes });
        }
        let retry_after = parse_retry_after(response.retry_after.as_deref());
        match response.status {
            // Only 200 is a complete successful answer. A 206 (or any other
            // 2xx) is not a full replacement page and must never be accepted.
            200 => Ok(()),
            401 => Err(GoogleCalendarError::Unauthorized),
            403 => Err(classify_forbidden(&response.body, retry_after)),
            404 => Err(GoogleCalendarError::NotFound),
            429 => Err(GoogleCalendarError::RateLimited { retry_after }),
            status @ 500..=599 => Err(GoogleCalendarError::Server { status, retry_after }),
            status => Err(GoogleCalendarError::UnexpectedStatus(status)),
        }
    }
}

fn validate_access_token(access_token: &str) -> Result<(), GoogleCalendarError> {
    if access_token.is_empty()
        || !access_token.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(GoogleCalendarError::InvalidRequest);
    }
    Ok(())
}

fn calendar_list_url(page_token: Option<&str>) -> Result<Url, GoogleCalendarError> {
    let mut url = Url::parse(&format!("{GOOGLE_API_ORIGIN}{CALENDAR_LIST_PATH}"))
        .map_err(|_| GoogleCalendarError::InvalidRequest)?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("showHidden", "true")
            .append_pair("maxResults", CALENDAR_LIST_MAX_RESULTS)
            .append_pair("fields", CALENDAR_LIST_FIELDS);
        if let Some(token) = page_token {
            query.append_pair("pageToken", token);
        }
    }
    Ok(url)
}

fn events_url(
    calendar_id: &GoogleCalendarId,
    week: CalendarWeek,
    page_token: Option<&str>,
) -> Result<Url, GoogleCalendarError> {
    let encoded = encode_calendar_id(calendar_id.as_str())?;
    let path = format!("{EVENTS_PATH_PREFIX}{encoded}/events");
    let mut url = Url::parse(&format!("{GOOGLE_API_ORIGIN}{path}"))
        .map_err(|_| GoogleCalendarError::InvalidCalendarId)?;
    // The URL parser normalizes dot segments before any request exists. The two
    // rejected ids above are the only inputs that could change this route.
    if url.path() != path {
        return Err(GoogleCalendarError::InvalidCalendarId);
    }
    let time_min = week.start_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    let time_max = week.end_utc().to_rfc3339_opts(SecondsFormat::Secs, true);
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("singleEvents", "true")
            .append_pair("showDeleted", "true")
            .append_pair("timeMin", &time_min)
            .append_pair("timeMax", &time_max)
            .append_pair("timeZone", week.timezone().name())
            .append_pair("maxResults", EVENTS_MAX_RESULTS)
            .append_pair("fields", EVENTS_FIELDS);
        if let Some(token) = page_token {
            query.append_pair("pageToken", token);
        }
    }
    Ok(url)
}

/// Percent-encode every byte except ALPHA / DIGIT / "-" / "_" / "~" as one
/// path segment. "." and ".." cannot be represented: WHATWG URL parsing
/// collapses their percent-encoded spellings too, so they are refused before
/// any request instead of being allowed to replace the API route.
fn encode_calendar_id(id: &str) -> Result<String, GoogleCalendarError> {
    if id == "." || id == ".." {
        return Err(GoogleCalendarError::InvalidCalendarId);
    }
    let mut encoded = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    Ok(encoded)
}

pub(super) fn parse_retry_after(raw: Option<&str>) -> Option<GoogleRetryAfter> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return raw.parse::<u64>().ok().map(GoogleRetryAfter::Seconds);
    }
    DateTime::parse_from_rfc2822(raw)
        .ok()
        .map(|at| GoogleRetryAfter::At(at.with_timezone(&Utc)))
}

fn normalized_reason(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn reason_is_quota(reason: &str) -> bool {
    matches!(
        normalized_reason(reason).as_str(),
        "ratelimitexceeded"
            | "userratelimitexceeded"
            | "quotaexceeded"
            | "dailylimitexceeded"
            | "calendarlimitsexceeded"
            | "calendarusagelimitexceeded"
            | "resourceexhausted"
    )
}

fn reason_is_access_lost(reason: &str) -> bool {
    matches!(
        normalized_reason(reason).as_str(),
        "forbidden"
            | "insufficientpermissions"
            | "domainpublicaccessdenied"
            | "accessdenied"
            | "autherror"
            | "unauthenticated"
            | "unauthorized"
    )
}

/// Google puts the machine-readable reason in error.errors[].reason, and newer
/// responses also in error.details[].reason / error.status. Quota is checked
/// first because quota 403 responses can carry status PERMISSION_DENIED.
fn classify_forbidden(
    body: &[u8],
    retry_after: Option<GoogleRetryAfter>,
) -> GoogleCalendarError {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let error = value.get("error");
    let mut quota = false;
    let mut access_lost = false;
    if let Some(error) = error {
        let status = error.get("status").and_then(Value::as_str).unwrap_or("");
        quota = normalized_reason(status) == "resourceexhausted";
        access_lost = matches!(
            normalized_reason(status).as_str(),
            "permissiondenied" | "unauthenticated"
        );
        for key in ["errors", "details"] {
            let reasons = error
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("reason").and_then(Value::as_str));
            for reason in reasons {
                quota |= reason_is_quota(reason);
                access_lost |= reason_is_access_lost(reason);
            }
        }
    }
    if quota {
        GoogleCalendarError::QuotaExceeded { retry_after }
    } else if access_lost {
        GoogleCalendarError::AccessLost
    } else {
        GoogleCalendarError::Forbidden
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListPage<T> {
    next_page_token: Option<String>,
    items: Option<Vec<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCalendar {
    id: String,
    summary: Option<String>,
    summary_override: Option<String>,
    access_role: Option<String>,
    hidden: Option<bool>,
    selected: Option<bool>,
    primary: Option<bool>,
    deleted: Option<bool>,
    time_zone: Option<String>,
}

fn convert_calendar(raw: RawCalendar) -> Result<GoogleCalendar, GoogleCalendarError> {
    let id = GoogleCalendarId::new(raw.id).map_err(|_| GoogleCalendarError::MalformedResponse)?;
    Ok(GoogleCalendar {
        id,
        display_name: raw.summary_override.or(raw.summary),
        access_role: GoogleAccessRole::parse(raw.access_role.as_deref()),
        hidden: raw.hidden.unwrap_or(false),
        selected: raw.selected.unwrap_or(true),
        primary: raw.primary.unwrap_or(false),
        deleted: raw.deleted.unwrap_or(false),
        time_zone: raw.time_zone,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEvent {
    id: String,
    status: Option<String>,
    summary: Option<String>,
    location: Option<String>,
    transparency: Option<String>,
    start: Option<RawEventTime>,
    end: Option<RawEventTime>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEventTime {
    date_time: Option<String>,
    date: Option<String>,
}

enum ParsedTime {
    Utc(DateTime<Utc>),
    Date(NaiveDate),
}

enum EventItem {
    Cancelled(GoogleEventId),
    Instance(GoogleDatedInstance),
}

fn parse_event_time(raw: Option<&RawEventTime>) -> Result<ParsedTime, GoogleCalendarError> {
    let raw = raw.ok_or(GoogleCalendarError::MalformedResponse)?;
    if let Some(date_time) = raw.date_time.as_deref() {
        let parsed = DateTime::parse_from_rfc3339(date_time)
            .map_err(|_| GoogleCalendarError::MalformedResponse)?;
        return Ok(ParsedTime::Utc(parsed.with_timezone(&Utc)));
    }
    if let Some(date) = raw.date.as_deref() {
        let parsed = NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map_err(|_| GoogleCalendarError::MalformedResponse)?;
        return Ok(ParsedTime::Date(parsed));
    }
    Err(GoogleCalendarError::MalformedResponse)
}

fn convert_event(raw: RawEvent) -> Result<EventItem, GoogleCalendarError> {
    let id = GoogleEventId::new(raw.id).map_err(|_| GoogleCalendarError::MalformedResponse)?;
    if raw.status.as_deref() == Some("cancelled") {
        // A cancelled item may legitimately have no start/end at all. It still
        // suppresses its event.id, regardless of the page/order it arrived in.
        return Ok(EventItem::Cancelled(id));
    }
    let start = parse_event_time(raw.start.as_ref())?;
    let end = parse_event_time(raw.end.as_ref())?;
    let time = match (start, end) {
        (ParsedTime::Utc(start), ParsedTime::Utc(end)) => {
            if end < start {
                return Err(GoogleCalendarError::MalformedResponse);
            }
            GoogleInstanceTime::Utc { start, end }
        }
        (ParsedTime::Date(start_date), ParsedTime::Date(end_date)) => {
            if end_date < start_date {
                return Err(GoogleCalendarError::MalformedResponse);
            }
            GoogleInstanceTime::LocalDate { start_date, end_date }
        }
        _ => return Err(GoogleCalendarError::MalformedResponse),
    };
    Ok(EventItem::Instance(GoogleDatedInstance {
        event_id: id,
        title: raw.summary.unwrap_or_default(),
        location: raw.location,
        time,
        transparent: raw.transparency.as_deref() == Some("transparent"),
        tentative: raw.status.as_deref() == Some("tentative"),
    }))
}

fn overlaps_week(
    instance: &GoogleDatedInstance,
    week_start: DateTime<Utc>,
    week_end: DateTime<Utc>,
    monday: NaiveDate,
    next_monday: NaiveDate,
) -> bool {
    match &instance.time {
        GoogleInstanceTime::Utc { start, end } => *start < week_end && *end > week_start,
        // Google's all-day end date is exclusive and dates are calendar-local:
        // compare them with the local Monday dates of the same verified week.
        GoogleInstanceTime::LocalDate { start_date, end_date } => {
            *end_date > monday && *start_date < next_monday
        }
    }
}