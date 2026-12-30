//! Versioned, validated, in-memory export and import of `CalendarStore`.
//!
//! The export is a plain JSON envelope with an explicit version. It contains
//! credentials, calendar ids and event text, so it is NOT for logs or schedule
//! export: the owner must protect the bytes (for example with DPAPI before any
//! file write). This module itself performs no I/O.
//!
//! Import validates every field and builds a completely new store: profile ids
//! are assigned again from one, no request ticket or generation survives, and
//! restored access never calls `login`. A restored account keeps its exact
//! 401/403/Retry-After state, so recovery cannot silently grant access again.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::discovery::Credentials;
use crate::error::{CalendarError, TransportError, UrlRejection};
use crate::href::validate_yandex_url;
use crate::ical::{CalendarEvent, RecurrenceId};
use crate::snapshots::{
    CalendarStore, CollectionState, ProfileId, ProfileState, Provider, SnapshotKey, StoredSnapshot,
    StoreError,
};
use crate::transport::{RetryAfter, Transport};
use crate::week::{local_day_start, CalendarWeek};

// START_MODULE_CONTRACT
//   PURPOSE: Versioned in-memory export and strict import of the complete persistent CalendarStore state.
//   SCOPE: Serialization, validation of bindings, week bounds, events, rights and deadlines; new profile ids and no tickets. No I/O.
//   DEPENDS: none
//   LINKS: M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   StoreExport - opaque, redacted, validated versioned transfer value.
//   STORE_EXPORT_VERSION - currently supported export envelope version.
//   CalendarStore::export_state - capture the persistent store state without tickets.
//   CalendarStore::import_state - validate and build a fresh store with new ProfileIds.
// END_MODULE_MAP

/// Version of the store export envelope understood by this build.
pub const STORE_EXPORT_VERSION: u32 = 1;

const PROVIDER_YANDEX: &str = "yandex";

/// Safe, validated in-memory transfer value for one whole calendar store.
///
/// It contains all accounts, calendar flags, errors, weeks and snapshots but
/// no tickets. Its `Debug` output never contains account, URL or event data.
/// The bytes returned by `to_bytes` are a secret: protect them before storing.
#[derive(Clone, PartialEq, Eq)]
pub struct StoreExport {
    repr: ExportEnvelope,
}

impl StoreExport {
    /// The version written into this envelope.
    pub fn version(&self) -> u32 {
        self.repr.version
    }

    /// Serialize the validated envelope. The result is secret account data.
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&self.repr).expect("a validated store export always serializes")
    }

    /// Parse and fully validate one export envelope.
    ///
    /// Malformed or internally inconsistent data yields a static, payload-free
    /// `StoreError`; a different envelope version yields
    /// `StoreError::UnsupportedStateVersion`.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, StoreError> {
        #[derive(Deserialize)]
        struct VersionProbe {
            version: u32,
        }

        let probe: VersionProbe =
            serde_json::from_slice(bytes).map_err(|_| invalid("malformed"))?;
        if probe.version != STORE_EXPORT_VERSION {
            return Err(StoreError::UnsupportedStateVersion(probe.version));
        }
        let repr: ExportEnvelope =
            serde_json::from_slice(bytes).map_err(|_| invalid("malformed"))?;
        validate_export(&repr)?;
        Ok(Self { repr })
    }
}

impl fmt::Debug for StoreExport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreExport")
            .field("version", &self.repr.version)
            .field("profiles", &self.repr.profiles.len())
            .finish_non_exhaustive()
    }
}

impl CalendarStore {
    /// Capture every persistent part of this store in a versioned transfer value.
    ///
    /// Tickets, active request serials and access generations are deliberately
    /// absent: after an import no earlier ticket is valid.
    pub fn export_state(&self) -> StoreExport {
        let repr = ExportEnvelope {
            version: STORE_EXPORT_VERSION,
            profiles: self.profiles.iter().map(export_profile).collect(),
        };
        StoreExport { repr }
    }

    /// Build a new store from a validated export.
    ///
    /// The result has its own store identity, fresh profile ids starting at
    /// one, fresh generations and no tickets. Authorization, forbidden
    /// collections, errors, week choices, Retry-After deadlines and snapshots
    /// are restored exactly; this does not call `login`.
    pub fn import_state(
        transport: Arc<dyn Transport>,
        export: StoreExport,
    ) -> Result<Self, StoreError> {
        validate_export(&export.repr)?;
        let count = export.repr.profiles.len();
        let mut store = CalendarStore::new(transport);
        let mut profiles = Vec::with_capacity(count);
        for (index, profile) in export.repr.profiles.iter().enumerate() {
            let id = ProfileId(
                u64::try_from(index)
                    .map_err(|_| invalid("profile index"))?
                    .checked_add(1)
                    .ok_or_else(|| invalid("profile index"))?,
            );
            profiles.push(build_profile(profile, id)?);
        }
        store.next_profile = u64::try_from(count)
            .map_err(|_| invalid("profile count"))?
            .checked_add(1)
            .ok_or_else(|| invalid("profile count"))?;
        store.profiles = profiles;
        Ok(store)
    }
}

// ---- wire representation ---------------------------------------------------

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportEnvelope {
    version: u32,
    profiles: Vec<ExportProfile>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportProfile {
    provider: String,
    login: String,
    credentials: ExportCredentials,
    authorized: bool,
    principal: Option<String>,
    collections: Vec<ExportCollection>,
    week: Option<ExportWeek>,
    retry_until: Option<ExportTime>,
    retry_status: Option<u16>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportCredentials {
    username: String,
    app_password: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportCollection {
    href: String,
    display_name: Option<String>,
    selected: bool,
    visible: bool,
    forbidden: bool,
    snapshot: Option<ExportSnapshot>,
    last_error: Option<ExportCalendarError>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportSnapshot {
    provider: String,
    /// Normalized login of the profile that owns this snapshot.
    login: String,
    principal: String,
    href: String,
    week: ExportWeek,
    fetched_at: ExportTime,
    events: Vec<ExportEvent>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportWeek {
    monday: String,
    timezone: String,
    start_utc: ExportTime,
    end_utc: ExportTime,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportEvent {
    uid: String,
    recurrence_id: Option<ExportRecurrenceId>,
    title: String,
    location: Option<String>,
    start: ExportTime,
    end: ExportTime,
    all_day: bool,
    start_date: Option<String>,
    end_date: Option<String>,
    transparent: bool,
    tentative: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExportRecurrenceId {
    Date(String),
    DateTime(ExportTime),
}

/// Exact signed seconds plus a nanoseconds fraction. The i128 keeps the whole
/// SystemTime range representable while remaining a plain JSON number.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportTime {
    secs: i128,
    nanos: u32,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum ExportCalendarError {
    InvalidCredentials,
    InvalidLimits,
    InvalidUrl(ExportUrlRejection),
    Transport(ExportTransportError),
    RedirectBlocked { status: u16 },
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited {
        status: u16,
        retry_after: Option<ExportRetryAfter>,
    },
    UnexpectedStatus { status: u16 },
    XmlMalformed,
    XmlDtdForbidden,
    XmlTooComplex,
    NotMultistatus,
    MissingPrincipal,
    MissingCalendarHomeSet,
    InvalidDavResponse(String),
    IncompleteResponse(String),
    InvalidCalendar(String),
    InvalidWeek,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum ExportTransportError {
    Timeout,
    Network,
    Tls,
    Protocol,
    ResponseTooLarge { limit: usize },
    InvalidUrl(ExportUrlRejection),
    InvalidRequest,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExportUrlRejection {
    Unparseable,
    Empty,
    TooLong,
    ControlCharacter,
    Backslash,
    Scheme,
    Host,
    Port,
    UserInfo,
    Query,
    Fragment,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExportRetryAfter {
    Seconds(u64),
    DateTime(ExportTime),
}

// ---- export ---------------------------------------------------------------

fn export_profile(profile: &ProfileState) -> ExportProfile {
    ExportProfile {
        provider: PROVIDER_YANDEX.to_owned(),
        login: profile.identity.clone(),
        credentials: ExportCredentials {
            username: profile.credentials.username().to_owned(),
            app_password: profile.credentials.app_password().to_owned(),
        },
        authorized: profile.authorized,
        principal: profile.principal.as_ref().map(|url| url.as_str().to_owned()),
        collections: profile
            .collections
            .iter()
            .map(|collection| export_collection(collection, &profile.identity))
            .collect(),
        week: profile.week.as_ref().map(export_week),
        retry_until: profile.retry_until.map(export_system_time),
        retry_status: profile.retry_status,
    }
}

fn export_collection(collection: &CollectionState, login: &str) -> ExportCollection {
    ExportCollection {
        href: collection.href.as_str().to_owned(),
        display_name: collection.display_name.clone(),
        selected: collection.selected,
        visible: collection.visible,
        forbidden: collection.forbidden,
        snapshot: collection
            .snapshot
            .as_ref()
            .map(|snapshot| export_snapshot(snapshot, login)),
        last_error: collection.last_error.as_ref().map(export_calendar_error),
    }
}

fn export_snapshot(snapshot: &StoredSnapshot, login: &str) -> ExportSnapshot {
    ExportSnapshot {
        provider: snapshot.key.provider.as_str().to_owned(),
        login: login.to_owned(),
        principal: snapshot.key.principal.as_str().to_owned(),
        href: snapshot.key.href.as_str().to_owned(),
        week: export_week(&snapshot.key.week),
        fetched_at: export_system_time(snapshot.fetched_at),
        events: snapshot.events.iter().map(export_event).collect(),
    }
}

fn export_week(week: &CalendarWeek) -> ExportWeek {
    ExportWeek {
        monday: week.monday().to_string(),
        timezone: week.timezone().to_string(),
        start_utc: export_datetime(week.start_utc()),
        end_utc: export_datetime(week.end_utc()),
    }
}

fn export_event(event: &CalendarEvent) -> ExportEvent {
    ExportEvent {
        uid: event.uid.clone(),
        recurrence_id: event.recurrence_id.map(|value| match value {
            RecurrenceId::Date(date) => ExportRecurrenceId::Date(date.to_string()),
            RecurrenceId::DateTime(moment) => {
                ExportRecurrenceId::DateTime(export_datetime(moment))
            }
        }),
        title: event.title.clone(),
        location: event.location.clone(),
        start: export_datetime(event.start),
        end: export_datetime(event.end),
        all_day: event.all_day,
        start_date: event.start_date.map(|date| date.to_string()),
        end_date: event.end_date.map(|date| date.to_string()),
        transparent: event.transparent,
        tentative: event.tentative,
    }
}

fn export_datetime(value: DateTime<Utc>) -> ExportTime {
    ExportTime {
        secs: i128::from(value.timestamp()),
        nanos: value.timestamp_subsec_nanos(),
    }
}

fn export_system_time(value: SystemTime) -> ExportTime {
    match value.duration_since(UNIX_EPOCH) {
        Ok(duration) => ExportTime {
            secs: i128::from(duration.as_secs()),
            nanos: duration.subsec_nanos(),
        },
        Err(error) => {
            let duration = error.duration();
            if duration.subsec_nanos() == 0 {
                ExportTime {
                    secs: -i128::from(duration.as_secs()),
                    nanos: 0,
                }
            } else {
                // Floor to whole seconds: epoch - 0.5s is secs=-1, nanos=5e8.
                ExportTime {
                    secs: -i128::from(duration.as_secs()) - 1,
                    nanos: 1_000_000_000 - duration.subsec_nanos(),
                }
            }
        }
    }
}

fn export_calendar_error(error: &CalendarError) -> ExportCalendarError {
    match error {
        CalendarError::InvalidCredentials => ExportCalendarError::InvalidCredentials,
        CalendarError::InvalidLimits => ExportCalendarError::InvalidLimits,
        CalendarError::InvalidUrl(reason) => {
            ExportCalendarError::InvalidUrl(export_url_rejection(*reason))
        }
        CalendarError::Transport(error) => ExportCalendarError::Transport(match error {
            TransportError::Timeout => ExportTransportError::Timeout,
            TransportError::Network => ExportTransportError::Network,
            TransportError::Tls => ExportTransportError::Tls,
            TransportError::Protocol => ExportTransportError::Protocol,
            TransportError::ResponseTooLarge { limit } => {
                ExportTransportError::ResponseTooLarge { limit: *limit }
            }
            TransportError::InvalidUrl(reason) => {
                ExportTransportError::InvalidUrl(export_url_rejection(*reason))
            }
            TransportError::InvalidRequest => ExportTransportError::InvalidRequest,
            TransportError::Other => ExportTransportError::Other,
        }),
        CalendarError::RedirectBlocked { status } => ExportCalendarError::RedirectBlocked {
            status: *status,
        },
        CalendarError::Unauthorized => ExportCalendarError::Unauthorized,
        CalendarError::Forbidden => ExportCalendarError::Forbidden,
        CalendarError::NotFound => ExportCalendarError::NotFound,
        CalendarError::RateLimited {
            status,
            retry_after,
        } => ExportCalendarError::RateLimited {
            status: *status,
            retry_after: retry_after.map(|value| match value {
                RetryAfter::Seconds(seconds) => ExportRetryAfter::Seconds(seconds),
                RetryAfter::DateTime(when) => {
                    ExportRetryAfter::DateTime(export_system_time(when))
                }
            }),
        },
        CalendarError::UnexpectedStatus { status } => {
            ExportCalendarError::UnexpectedStatus { status: *status }
        }
        CalendarError::XmlMalformed => ExportCalendarError::XmlMalformed,
        CalendarError::XmlDtdForbidden => ExportCalendarError::XmlDtdForbidden,
        CalendarError::XmlTooComplex => ExportCalendarError::XmlTooComplex,
        CalendarError::NotMultistatus => ExportCalendarError::NotMultistatus,
        CalendarError::MissingPrincipal => ExportCalendarError::MissingPrincipal,
        CalendarError::MissingCalendarHomeSet => ExportCalendarError::MissingCalendarHomeSet,
        CalendarError::InvalidDavResponse(label) => {
            ExportCalendarError::InvalidDavResponse((*label).to_owned())
        }
        CalendarError::IncompleteResponse(label) => {
            ExportCalendarError::IncompleteResponse((*label).to_owned())
        }
        CalendarError::InvalidCalendar(label) => {
            ExportCalendarError::InvalidCalendar((*label).to_owned())
        }
        CalendarError::InvalidWeek => ExportCalendarError::InvalidWeek,
    }
}

fn export_url_rejection(reason: UrlRejection) -> ExportUrlRejection {
    match reason {
        UrlRejection::Unparseable => ExportUrlRejection::Unparseable,
        UrlRejection::Empty => ExportUrlRejection::Empty,
        UrlRejection::TooLong => ExportUrlRejection::TooLong,
        UrlRejection::ControlCharacter => ExportUrlRejection::ControlCharacter,
        UrlRejection::Backslash => ExportUrlRejection::Backslash,
        UrlRejection::Scheme => ExportUrlRejection::Scheme,
        UrlRejection::Host => ExportUrlRejection::Host,
        UrlRejection::Port => ExportUrlRejection::Port,
        UrlRejection::UserInfo => ExportUrlRejection::UserInfo,
        UrlRejection::Query => ExportUrlRejection::Query,
        UrlRejection::Fragment => ExportUrlRejection::Fragment,
    }
}

// ---- import and validation ------------------------------------------------

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidState(reason)
}

fn validate_export(repr: &ExportEnvelope) -> Result<(), StoreError> {
    if repr.version != STORE_EXPORT_VERSION {
        return Err(StoreError::UnsupportedStateVersion(repr.version));
    }
    let mut logins = HashSet::new();
    for (index, profile) in repr.profiles.iter().enumerate() {
        let index = u64::try_from(index).map_err(|_| invalid("profile index"))?;
        let state = build_profile(profile, ProfileId(index + 1))?;
        if !logins.insert(state.identity.clone()) {
            return Err(invalid("duplicate login"));
        }
    }
    Ok(())
}

fn build_profile(source: &ExportProfile, id: ProfileId) -> Result<ProfileState, StoreError> {
    if source.provider != PROVIDER_YANDEX {
        return Err(invalid("provider"));
    }
    let credentials = Credentials::new(
        source.credentials.username.clone(),
        source.credentials.app_password.clone(),
    )
    .map_err(|_| invalid("credentials"))?;
    if credentials.username() != source.credentials.username {
        return Err(invalid("credentials"));
    }
    if credentials.username().to_lowercase() != source.login {
        return Err(invalid("login"));
    }

    let principal = source
        .principal
        .as_deref()
        .map(parse_url)
        .transpose()?;
    if principal.is_none() && !source.collections.is_empty() {
        return Err(invalid("principal"));
    }

    let week = source.week.as_ref().map(parse_week).transpose()?;

    if source.retry_until.is_some() != source.retry_status.is_some() {
        return Err(invalid("retry"));
    }
    if let Some(status) = source.retry_status {
        if status != 429 && status != 503 {
            return Err(invalid("retry status"));
        }
    }
    let retry_until = source.retry_until.map(parse_system_time).transpose()?;
    if !source.authorized && retry_until.is_some() {
        return Err(invalid("unauthorized retry"));
    }

    let mut hrefs = HashSet::new();
    let mut collections = Vec::with_capacity(source.collections.len());
    for collection in &source.collections {
        collections.push(build_collection(
            collection,
            principal.as_ref(),
            &source.login,
            id,
            &mut hrefs,
        )?);
    }
    if !source.authorized && collections.iter().any(|c| c.snapshot.is_some()) {
        return Err(invalid("unauthorized snapshot"));
    }

    Ok(ProfileState {
        id,
        identity: source.login.clone(),
        credentials,
        generation: 1,
        authorized: source.authorized,
        principal,
        collections,
        week,
        active_discovery: None,
        retry_until,
        retry_status: source.retry_status,
    })
}

fn build_collection(
    source: &ExportCollection,
    principal: Option<&Url>,
    login: &str,
    profile: ProfileId,
    hrefs: &mut HashSet<String>,
) -> Result<CollectionState, StoreError> {
    let href = parse_url(&source.href)?;
    if !hrefs.insert(href.as_str().to_owned()) {
        return Err(invalid("duplicate href"));
    }
    if !source.selected
        && (source.forbidden || source.snapshot.is_some() || source.last_error.is_some())
    {
        return Err(invalid("unselected collection"));
    }
    if source.forbidden && source.snapshot.is_some() {
        return Err(invalid("forbidden snapshot"));
    }
    let last_error = source
        .last_error
        .as_ref()
        .map(import_calendar_error)
        .transpose()?;
    if source.forbidden && last_error.is_none() {
        return Err(invalid("forbidden without error"));
    }
    if !source.forbidden && last_error == Some(CalendarError::Forbidden) {
        return Err(invalid("forbidden error without flag"));
    }
    if source.snapshot.is_some()
        && matches!(
            &last_error,
            Some(CalendarError::Unauthorized | CalendarError::Forbidden)
        )
    {
        return Err(invalid("snapshot with access-loss error"));
    }
    let snapshot = source
        .snapshot
        .as_ref()
        .map(|snapshot| build_snapshot(snapshot, principal, login, &href, profile))
        .transpose()?;
    Ok(CollectionState {
        href,
        display_name: source.display_name.clone(),
        selected: source.selected,
        visible: source.visible,
        forbidden: source.forbidden,
        snapshot,
        last_error,
        active: None,
    })
}

fn build_snapshot(
    source: &ExportSnapshot,
    principal: Option<&Url>,
    login: &str,
    href: &Url,
    profile: ProfileId,
) -> Result<StoredSnapshot, StoreError> {
    if source.provider != PROVIDER_YANDEX {
        return Err(invalid("snapshot provider"));
    }
    if source.login != login {
        return Err(invalid("snapshot login"));
    }
    let principal = principal.ok_or_else(|| invalid("snapshot principal"))?;
    let snapshot_principal = parse_url(&source.principal)?;
    if &snapshot_principal != principal {
        return Err(invalid("snapshot principal"));
    }
    let snapshot_href = parse_url(&source.href)?;
    if &snapshot_href != href {
        return Err(invalid("snapshot href"));
    }
    let week = parse_week(&source.week)?;
    let fetched_at = parse_system_time(source.fetched_at)?;
    let mut events = Vec::with_capacity(source.events.len());
    for event in &source.events {
        events.push(build_event(event, &week)?);
    }
    Ok(StoredSnapshot {
        key: SnapshotKey {
            provider: Provider::Yandex,
            profile,
            principal: principal.clone(),
            href: href.clone(),
            week,
        },
        events,
        fetched_at,
    })
}

fn build_event(source: &ExportEvent, week: &CalendarWeek) -> Result<CalendarEvent, StoreError> {
    if source.uid.is_empty() || source.uid.trim() != source.uid {
        return Err(invalid("event uid"));
    }
    if source.title.is_empty() || source.title.trim() != source.title {
        return Err(invalid("event title"));
    }
    if source
        .location
        .as_deref()
        .is_some_and(|location| location.is_empty() || location.trim() != location)
    {
        return Err(invalid("event location"));
    }
    let start = parse_datetime(source.start)?;
    let end = parse_datetime(source.end)?;
    if start >= end {
        return Err(invalid("event interval"));
    }
    if start >= week.end_utc() || end <= week.start_utc() {
        return Err(invalid("event week"));
    }

    let start_date = source.start_date.as_deref().map(parse_date).transpose()?;
    let end_date = source.end_date.as_deref().map(parse_date).transpose()?;
    if source.all_day {
        let (first, last) = match (start_date, end_date) {
            (Some(first), Some(last)) => (first, last),
            _ => return Err(invalid("all-day dates")),
        };
        if last <= first {
            return Err(invalid("all-day dates"));
        }
        let expected_start =
            local_day_start(first, week.timezone()).map_err(|_| invalid("all-day bounds"))?;
        let expected_end =
            local_day_start(last, week.timezone()).map_err(|_| invalid("all-day bounds"))?;
        if expected_start != start || expected_end != end {
            return Err(invalid("all-day bounds"));
        }
    } else if start_date.is_some() || end_date.is_some() {
        return Err(invalid("timed event dates"));
    }

    let recurrence_id = match &source.recurrence_id {
        None => None,
        Some(ExportRecurrenceId::Date(value)) => {
            Some(RecurrenceId::Date(parse_date(value)?))
        }
        Some(ExportRecurrenceId::DateTime(value)) => {
            Some(RecurrenceId::DateTime(parse_datetime(*value)?))
        }
    };

    Ok(CalendarEvent {
        uid: source.uid.clone(),
        recurrence_id,
        title: source.title.clone(),
        location: source.location.clone(),
        start,
        end,
        all_day: source.all_day,
        start_date,
        end_date,
        transparent: source.transparent,
        tentative: source.tentative,
    })
}

fn parse_url(value: &str) -> Result<Url, StoreError> {
    let url = Url::parse(value).map_err(|_| StoreError::InvalidUrl(UrlRejection::Unparseable))?;
    validate_yandex_url(&url).map_err(StoreError::InvalidUrl)?;
    Ok(url)
}

fn parse_date(value: &str) -> Result<NaiveDate, StoreError> {
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| invalid("date"))?;
    if date.to_string() != value {
        return Err(invalid("date"));
    }
    Ok(date)
}

fn parse_datetime(value: ExportTime) -> Result<DateTime<Utc>, StoreError> {
    if value.nanos >= 1_000_000_000 {
        return Err(invalid("time"));
    }
    let secs = i64::try_from(value.secs).map_err(|_| invalid("time"))?;
    DateTime::<Utc>::from_timestamp(secs, value.nanos).ok_or_else(|| invalid("time"))
}

fn parse_system_time(value: ExportTime) -> Result<SystemTime, StoreError> {
    if value.nanos >= 1_000_000_000 {
        return Err(invalid("time"));
    }
    if value.secs >= 0 {
        let secs = u64::try_from(value.secs).map_err(|_| invalid("time"))?;
        UNIX_EPOCH
            .checked_add(Duration::new(secs, value.nanos))
            .ok_or_else(|| invalid("time"))
    } else {
        let negative = value.secs.checked_neg().ok_or_else(|| invalid("time"))?;
        let secs = u64::try_from(negative).map_err(|_| invalid("time"))?;
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(secs))
            .and_then(|time| time.checked_add(Duration::from_nanos(u64::from(value.nanos))))
            .ok_or_else(|| invalid("time"))
    }
}

fn parse_week(source: &ExportWeek) -> Result<CalendarWeek, StoreError> {
    let monday =
        NaiveDate::parse_from_str(&source.monday, "%Y-%m-%d").map_err(|_| invalid("week"))?;
    if monday.to_string() != source.monday {
        return Err(invalid("week"));
    }
    let timezone = source
        .timezone
        .parse::<chrono_tz::Tz>()
        .map_err(|_| invalid("week timezone"))?;
    let week = CalendarWeek::from_monday(monday, timezone).map_err(|_| invalid("week"))?;
    if export_datetime(week.start_utc()) != source.start_utc
        || export_datetime(week.end_utc()) != source.end_utc
    {
        return Err(invalid("week bounds"));
    }
    Ok(week)
}

fn import_calendar_error(source: &ExportCalendarError) -> Result<CalendarError, StoreError> {
    Ok(match source {
        ExportCalendarError::InvalidCredentials => CalendarError::InvalidCredentials,
        ExportCalendarError::InvalidLimits => CalendarError::InvalidLimits,
        ExportCalendarError::InvalidUrl(reason) => {
            CalendarError::InvalidUrl(import_url_rejection(*reason))
        }
        ExportCalendarError::Transport(error) => {
            CalendarError::Transport(import_transport_error(error))
        }
        ExportCalendarError::RedirectBlocked { status } => {
            CalendarError::RedirectBlocked { status: *status }
        }
        ExportCalendarError::Unauthorized => CalendarError::Unauthorized,
        ExportCalendarError::Forbidden => CalendarError::Forbidden,
        ExportCalendarError::NotFound => CalendarError::NotFound,
        ExportCalendarError::RateLimited {
            status,
            retry_after,
        } => CalendarError::RateLimited {
            status: *status,
            retry_after: retry_after.as_ref().map(import_retry_after).transpose()?,
        },
        ExportCalendarError::UnexpectedStatus { status } => {
            CalendarError::UnexpectedStatus { status: *status }
        }
        ExportCalendarError::XmlMalformed => CalendarError::XmlMalformed,
        ExportCalendarError::XmlDtdForbidden => CalendarError::XmlDtdForbidden,
        ExportCalendarError::XmlTooComplex => CalendarError::XmlTooComplex,
        ExportCalendarError::NotMultistatus => CalendarError::NotMultistatus,
        ExportCalendarError::MissingPrincipal => CalendarError::MissingPrincipal,
        ExportCalendarError::MissingCalendarHomeSet => CalendarError::MissingCalendarHomeSet,
        ExportCalendarError::InvalidDavResponse(label) => {
            CalendarError::InvalidDavResponse(static_label(label)?)
        }
        ExportCalendarError::IncompleteResponse(label) => {
            CalendarError::IncompleteResponse(static_label(label)?)
        }
        ExportCalendarError::InvalidCalendar(label) => {
            CalendarError::InvalidCalendar(static_label(label)?)
        }
        ExportCalendarError::InvalidWeek => CalendarError::InvalidWeek,
    })
}

fn import_transport_error(source: &ExportTransportError) -> TransportError {
    match source {
        ExportTransportError::Timeout => TransportError::Timeout,
        ExportTransportError::Network => TransportError::Network,
        ExportTransportError::Tls => TransportError::Tls,
        ExportTransportError::Protocol => TransportError::Protocol,
        ExportTransportError::ResponseTooLarge { limit } => {
            TransportError::ResponseTooLarge { limit: *limit }
        }
        ExportTransportError::InvalidUrl(reason) => {
            TransportError::InvalidUrl(import_url_rejection(*reason))
        }
        ExportTransportError::InvalidRequest => TransportError::InvalidRequest,
        ExportTransportError::Other => TransportError::Other,
    }
}

fn import_url_rejection(reason: ExportUrlRejection) -> UrlRejection {
    match reason {
        ExportUrlRejection::Unparseable => UrlRejection::Unparseable,
        ExportUrlRejection::Empty => UrlRejection::Empty,
        ExportUrlRejection::TooLong => UrlRejection::TooLong,
        ExportUrlRejection::ControlCharacter => UrlRejection::ControlCharacter,
        ExportUrlRejection::Backslash => UrlRejection::Backslash,
        ExportUrlRejection::Scheme => UrlRejection::Scheme,
        ExportUrlRejection::Host => UrlRejection::Host,
        ExportUrlRejection::Port => UrlRejection::Port,
        ExportUrlRejection::UserInfo => UrlRejection::UserInfo,
        ExportUrlRejection::Query => UrlRejection::Query,
        ExportUrlRejection::Fragment => UrlRejection::Fragment,
    }
}

fn import_retry_after(source: &ExportRetryAfter) -> Result<RetryAfter, StoreError> {
    Ok(match source {
        ExportRetryAfter::Seconds(seconds) => RetryAfter::Seconds(*seconds),
        ExportRetryAfter::DateTime(when) => {
            RetryAfter::DateTime(parse_system_time(*when)?)
        }
    })
}

/// Recover a static error label only from the finite set this crate can emit.
/// Arbitrary text from a damaged envelope is rejected rather than leaked.
fn static_label(label: &str) -> Result<&'static str, StoreError> {
    KNOWN_ERROR_LABELS
        .iter()
        .copied()
        .find(|known| *known == label)
        .ok_or_else(|| invalid("error label"))
}

const KNOWN_ERROR_LABELS: &[&str] = &[
    "DAV error element",
    "DAV status code",
    "DAV status protocol",
    "DTEND type does not match DTSTART",
    "DURATION is out of range",
    "RECURRENCE-ID RANGE is not supported",
    "TZID on a UTC value",
    "all-day end date is out of range",
    "calendar data does not start with VCALENDAR",
    "conflicting property hrefs",
    "conflicting recurrence overrides",
    "content line without colon",
    "contradictory calendar-data status",
    "contradictory property status",
    "empty DAV status",
    "empty component name",
    "empty property name",
    "empty property parameter",
    "empty response href",
    "event end is out of range",
    "event ends before it starts",
    "folded first line",
    "invalid DATE value",
    "invalid DATE-TIME value",
    "invalid DURATION",
    "invalid all-day DURATION",
    "local time does not exist in its time zone",
    "malformed property parameter",
    "mismatched END",
    "missing DTSTART",
    "missing UID",
    "missing calendar-data",
    "missing resourcetype",
    "multiple VCALENDAR components",
    "multiple calendar-data properties",
    "property outside VCALENDAR",
    "propstat prop",
    "propstat status",
    "recurrence properties remain after expand",
    "response href",
    "response status",
    "result limit exceeded",
    "unbalanced END",
    "unbalanced VEVENT",
    "unknown TZID",
    "unterminated calendar data",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_calendar_error_variant_roundtrips_through_the_export_value() {
        let mut errors = vec![
            CalendarError::InvalidCredentials,
            CalendarError::InvalidLimits,
            CalendarError::RedirectBlocked { status: 302 },
            CalendarError::Unauthorized,
            CalendarError::Forbidden,
            CalendarError::NotFound,
            CalendarError::RateLimited {
                status: 429,
                retry_after: Some(RetryAfter::Seconds(120)),
            },
            CalendarError::RateLimited {
                status: 503,
                retry_after: Some(RetryAfter::DateTime(UNIX_EPOCH + Duration::from_secs(99))),
            },
            CalendarError::RateLimited {
                status: 503,
                retry_after: None,
            },
            CalendarError::UnexpectedStatus { status: 418 },
            CalendarError::XmlMalformed,
            CalendarError::XmlDtdForbidden,
            CalendarError::XmlTooComplex,
            CalendarError::NotMultistatus,
            CalendarError::MissingPrincipal,
            CalendarError::MissingCalendarHomeSet,
            CalendarError::InvalidDavResponse("DAV status code"),
            CalendarError::IncompleteResponse("missing calendar-data"),
            CalendarError::InvalidCalendar("unknown TZID"),
            CalendarError::InvalidWeek,
        ];

        let rejections = [
            UrlRejection::Unparseable,
            UrlRejection::Empty,
            UrlRejection::TooLong,
            UrlRejection::ControlCharacter,
            UrlRejection::Backslash,
            UrlRejection::Scheme,
            UrlRejection::Host,
            UrlRejection::Port,
            UrlRejection::UserInfo,
            UrlRejection::Query,
            UrlRejection::Fragment,
        ];
        for rejection in rejections {
            errors.push(CalendarError::InvalidUrl(rejection));
            errors.push(CalendarError::Transport(TransportError::InvalidUrl(rejection)));
        }
        errors.extend([
            CalendarError::Transport(TransportError::Timeout),
            CalendarError::Transport(TransportError::Network),
            CalendarError::Transport(TransportError::Tls),
            CalendarError::Transport(TransportError::Protocol),
            CalendarError::Transport(TransportError::ResponseTooLarge { limit: 4096 }),
            CalendarError::Transport(TransportError::InvalidRequest),
            CalendarError::Transport(TransportError::Other),
        ]);

        for error in &errors {
            let wire = export_calendar_error(error);
            let imported = import_calendar_error(&wire).unwrap();
            assert_eq!(&imported, error);
        }
        assert_eq!(static_label("SECRET-UNKNOWN").unwrap_err(), invalid("error label"));
    }

    #[test]
    fn enum_struct_variants_reject_unknown_fields() {
        assert!(serde_json::from_str::<ExportCalendarError>(
            r#"{"rate_limited":{"status":429,"retry_after":null,"junk":1}}"#
        )
        .is_err());
        assert!(serde_json::from_str::<ExportTransportError>(
            r#"{"response_too_large":{"limit":1,"junk":1}}"#
        )
        .is_err());
    }

    #[test]
    fn system_time_export_handles_pre_epoch_and_subsecond_values() {
        for time in [
            UNIX_EPOCH,
            UNIX_EPOCH + Duration::new(1_800_000_000, 123_456_789),
            UNIX_EPOCH - Duration::new(1, 0),
            UNIX_EPOCH - Duration::new(0, 500_000_000),
            UNIX_EPOCH - Duration::new(2, 700_000_000),
        ] {
            let roundtripped = parse_system_time(export_system_time(time)).unwrap();
            assert_eq!(roundtripped, time);
        }
    }
}
