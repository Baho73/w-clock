//! T-004: the Google account branch of the single DPAPI CalendarVault envelope.
//!
//! All Google state lives next to the Yandex store inside the same version 3
//! envelope, is written by the same single writer and is encrypted and
//! atomically replaced by the same code path. This module owns only the
//! Google storage model: accounts bound to client id + verified sub, tokens
//! validated through `GoogleTokenSet::from_stored`, calendar list entries,
//! per-calendar styles and snapshots, pause/interval, the last full success
//! time, the durable token-rotation marker and the separately tracked
//! unfinished calendar load marker. It performs no network I/O.

// START_MODULE_CONTRACT
//   PURPOSE: Persist and validate the Google branch of the one DPAPI CalendarVault envelope: bound tokens, account settings, calendar selection/styles/snapshots and durable unfinished markers.
//   SCOPE: Google account records inside the same envelope and writer; token binding to client id + sub via GoogleTokenSet::from_stored/GoogleBoundTokens; per-calendar snapshots keyed by sub+calendarId+week (zone and both UTC boundaries), styles, pause/interval, last full success; durable token-rotation and calendar-load markers; local-only disconnect tombstone; stale ticket rejection.
//   DEPENDS: M-CALENDAR-SYNC identity/vault/appearance, M-GOOGLE GoogleTokenSet/GoogleBoundTokens/GoogleCalendar/GoogleCalendarError, M-CALENDAR CalendarWeek
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-GOOGLE
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   GoogleAuthState - Active / RotationPending / LoginRequired; RotationPending is a live or interrupted refresh, LoginRequired needs a new sign-in.
//   GoogleStoredTokenRecord - persisted tokens bound to client id + sub, revalidated through GoogleTokenSet::from_stored.
//   GoogleSnapshot - one complete event list for one account+calendar week; contains the IANA zone and both real UTC boundaries.
//   GoogleCalendarState - list entry, Google flags, local selected/visible, style, unfinished load flag and optional snapshot.
//   GoogleAccountState - public immutable account summary without tokens: auth state, pause/interval, last full success, calendars.
//   GoogleTokenRefreshTicket / GoogleCalendarRefreshTicket - opaque one-shot capabilities issued only by the vault after a durable marker.
//   GoogleTokenRefreshOutcome / GoogleCalendarCompletion - accepted outcomes (new tokens, proven temporary failure, reauth, lost result; stored/failed snapshot).
//   CalendarVault::google_* and begin/complete methods - staged, persisted Google mutations on the existing single writer.
// END_MODULE_MAP

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::google::{
    GoogleAccessRole, GoogleCalendar, GoogleCalendarError, GoogleTokenSet,
};
use super::appearance::{CalendarStyle, GoogleAppearanceUpdate};
use super::coordinator::{GoogleDatedInstance, GoogleInstanceTime};
use super::identity::{
    CalendarCollectionKey, GoogleAccountKey, GoogleCalendarId, GoogleCalendarKey, GoogleClientId,
    GoogleEventId, GoogleSub, GoogleTokenBinding,
};
use super::vault::{
    CalendarVault, VaultError, DEFAULT_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES, MIN_INTERVAL_MINUTES,
};
use crate::google::GoogleBoundTokens;

/// Lifecycle of the OAuth authorization of one Google account.
///
/// `RotationPending` is written to disk BEFORE a token refresh request is
/// sent. It stays after a crash or a failed write of the new tokens: the old
/// refresh token must not be used again, so the account is blocked until a new
/// sign-in replaces the tokens. A proven temporary failure without rotation
/// clears the marker and restores `Active` with the same tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoogleAuthState {
    Active,
    RotationPending,
    LoginRequired,
}

impl GoogleAuthState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::RotationPending => "rotation_pending",
            Self::LoginRequired => "login_required",
        }
    }
}

/// One complete Google event list for one calendar and one verified local
/// week. The week owns the IANA zone and both real UTC boundaries, so an
/// answer for another week/zone can never be returned as this snapshot.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleSnapshot {
    pub week: w_clock_calendar::CalendarWeek,
    pub fetched_at: SystemTime,
    pub instances: Vec<GoogleDatedInstance>,
}

impl GoogleSnapshot {
    /// Age of this copy at the supplied local clock value; `None` only when
    /// the clock is earlier than the stored fetch time.
    pub fn age(&self, now: SystemTime) -> Option<Duration> {
        now.duration_since(self.fetched_at).ok()
    }

    /// True only for the exact same zone, Monday and UTC boundaries.
    pub fn matches_week(&self, week: &w_clock_calendar::CalendarWeek) -> bool {
        &self.week == week
    }

    fn new(
        week: w_clock_calendar::CalendarWeek,
        fetched_at: SystemTime,
        mut instances: Vec<GoogleDatedInstance>,
    ) -> Result<Self, &'static str> {
        if StoredTime::new(fetched_at).is_none() {
            return Err("google time");
        }
        for instance in &instances {
            check_instance(instance)?;
        }
        instances.sort_by(|left, right| left.event_id.cmp(&right.event_id));
        for pair in instances.windows(2) {
            if pair[0].event_id == pair[1].event_id {
                return Err("duplicate google event");
            }
        }
        Ok(Self { week, fetched_at, instances })
    }
}

impl fmt::Debug for GoogleSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleSnapshot")
            .field("week", &"<redacted>")
            .field("fetched_at", &"<redacted>")
            .field("instances", &self.instances.len())
            .finish()
    }
}

/// One Google calendar entry plus the local settings of W-Clock. Selection
/// (the calendar is subscribed/fetched) and visibility (shown on the dial) are
/// independent. `style` is the persisted Google style branch; it never
/// enters the Yandex-only style records.
#[derive(Clone)]
pub struct GoogleCalendarState {
    pub id: GoogleCalendarId,
    pub display_name: Option<String>,
    pub access_role: GoogleAccessRole,
    pub hidden: bool,
    pub listed_selected: bool,
    pub primary: bool,
    pub deleted: bool,
    pub time_zone: Option<String>,
    pub selected: bool,
    pub visible: bool,
    pub style: CalendarStyle,
    /// A calendar load was started and its outcome has not been recorded yet.
    /// After a restart the snapshot of this calendar alone is dropped.
    pub unfinished: bool,
    pub snapshot: Option<GoogleSnapshot>,
    active_refresh: Option<u64>,
}

impl GoogleCalendarState {
    pub fn can_read_events(&self) -> bool {
        !self.deleted && self.access_role.can_read_events()
    }
}

impl fmt::Debug for GoogleCalendarState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleCalendarState")
            .field("id", &self.id)
            .field("display_name", &self.display_name.as_ref().map(|_| "<redacted>"))
            .field("access_role", &self.access_role)
            .field("hidden", &self.hidden)
            .field("listed_selected", &self.listed_selected)
            .field("primary", &self.primary)
            .field("deleted", &self.deleted)
            .field("time_zone", &self.time_zone.as_ref().map(|_| "<redacted>"))
            .field("selected", &self.selected)
            .field("visible", &self.visible)
            .field("style", &self.style)
            .field("unfinished", &self.unfinished)
            .field("snapshot", &self.snapshot)
            .finish()
    }
}

/// Public account summary. Tokens are deliberately not part of this view;
/// use `CalendarVault::google_bound_tokens` which returns them only while the
/// account is active and not deleting.
#[derive(Clone)]
pub struct GoogleAccountState {
    pub account: GoogleAccountKey,
    pub client_id: GoogleClientId,
    pub auth_state: GoogleAuthState,
    pub paused: bool,
    pub interval_minutes: u32,
    pub deleting: bool,
    pub last_full_success: Option<SystemTime>,
    pub calendars: Vec<GoogleCalendarState>,
    tokens: Option<GoogleTokenRecord>,
    active_token_refresh: Option<u64>,
}

impl GoogleAccountState {
    pub fn calendar(&self, calendar_id: &GoogleCalendarId) -> Option<&GoogleCalendarState> {
        self.calendars.iter().find(|calendar| &calendar.id == calendar_id)
    }

    /// The snapshot of one calendar only when its exact week, zone and UTC
    /// boundaries match the requested week.
    pub fn snapshot(
        &self,
        calendar_id: &GoogleCalendarId,
        week: &w_clock_calendar::CalendarWeek,
    ) -> Option<&GoogleSnapshot> {
        let snapshot = self.calendar(calendar_id)?.snapshot.as_ref()?;
        snapshot.matches_week(week).then_some(snapshot)
    }
}

impl fmt::Debug for GoogleAccountState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAccountState")
            .field("account", &self.account)
            .field("client_id", &self.client_id)
            .field("auth_state", &self.auth_state)
            .field("paused", &self.paused)
            .field("interval_minutes", &self.interval_minutes)
            .field("deleting", &self.deleting)
            .field("last_full_success", &self.last_full_success)
            .field("calendars", &self.calendars.len())
            .finish()
    }
}

/// In-memory Google branch. It is never a second writer: every change is
/// staged on a clone and written by `CalendarVault`'s one envelope path.
#[derive(Clone)]
pub(super) struct GoogleState {
    accounts: BTreeMap<GoogleAccountKey, GoogleAccountState>,
    next_serial: u64,
}

impl Default for GoogleState {
    fn default() -> Self {
        Self { accounts: BTreeMap::new(), next_serial: 1 }
    }
}

impl GoogleState {
    fn take_serial(&mut self) -> u64 {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1);
        if self.next_serial == 0 {
            self.next_serial = 1;
        }
        serial
    }

    /// Apply the Google part of one appearance update to this candidate state.
    /// Only the calendar's visibility and 1..=16 style change; the durable
    /// identity is the Google calendar key inside the transient target. A
    /// missing/deleting account/calendar, a duplicate target or an invalid
    /// style rejects the whole batch before anything is published.
    pub(super) fn apply_appearance(
        &mut self,
        changes: &[GoogleAppearanceUpdate],
    ) -> Result<(), VaultError> {
        let mut seen = BTreeSet::new();
        for change in changes {
            if change.target.collection.account() != change.target.session.account {
                return Err(VaultError::AppearanceTarget);
            }
            let CalendarCollectionKey::Google(key) = &change.target.collection else {
                return Err(VaultError::AppearanceTarget);
            };
            if !seen.insert(key.clone()) {
                return Err(VaultError::InvalidAppearance("повтор календаря"));
            }
            change
                .style
                .validate()
                .map_err(|error| VaultError::InvalidAppearance(error.text()))?;
            let account = self
                .accounts
                .get_mut(key.account())
                .ok_or(VaultError::AppearanceTarget)?;
            if account.deleting {
                return Err(VaultError::GoogleDeletionPending);
            }
            let calendar = account
                .calendars
                .iter_mut()
                .find(|calendar| &calendar.id == key.calendar_id())
                .ok_or(VaultError::AppearanceTarget)?;
            calendar.visible = change.visible;
            calendar.style = change.style;
        }
        Ok(())
    }

    /// Read-only recovery after opening a vault: a calendar whose load never
    /// got an outcome loses only its own snapshot and must be checked again.
    /// The token-rotation marker is independent and is not touched here.
    pub(super) fn recover_after_open(&mut self) {
        for account in self.accounts.values_mut() {
            for calendar in &mut account.calendars {
                if calendar.unfinished {
                    calendar.snapshot = None;
                    calendar.active_refresh = None;
                }
            }
            account.active_token_refresh = None;
        }
    }
}

/// Opaque one-shot capability for a token refresh. Issued only after the
/// RotationPending marker reached the envelope.
pub struct GoogleTokenRefreshTicket {
    account: GoogleAccountKey,
    serial: u64,
}

impl GoogleTokenRefreshTicket {
    pub fn account(&self) -> &GoogleAccountKey {
        &self.account
    }
}

impl fmt::Debug for GoogleTokenRefreshTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleTokenRefreshTicket")
            .field("account", &self.account)
            .field("serial", &self.serial)
            .finish()
    }
}

/// Opaque one-shot capability for one calendar events.list read of one week.
/// Issued only after the calendar's unfinished marker reached the envelope.
pub struct GoogleCalendarRefreshTicket {
    account: GoogleAccountKey,
    calendar_id: GoogleCalendarId,
    week: w_clock_calendar::CalendarWeek,
    serial: u64,
}

impl GoogleCalendarRefreshTicket {
    pub fn account(&self) -> &GoogleAccountKey {
        &self.account
    }

    pub fn calendar_id(&self) -> &GoogleCalendarId {
        &self.calendar_id
    }

    pub fn week(&self) -> &w_clock_calendar::CalendarWeek {
        &self.week
    }
}

impl fmt::Debug for GoogleCalendarRefreshTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleCalendarRefreshTicket")
            .field("account", &self.account)
            .field("calendar_id", &self.calendar_id)
            .field("week", &"<redacted>")
            .field("serial", &self.serial)
            .finish()
    }
}

/// Accepted result of a token refresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleTokenRefreshOutcome {
    /// Google returned new tokens (with the old or a rotated refresh token).
    Refreshed(GoogleBoundTokens),
    /// A proven temporary failure without rotation: clear the marker and keep
    /// the existing tokens active.
    TemporaryFailure,
    /// invalid_grant / revoked authorization: drop the tokens and the
    /// snapshots and require a new interactive sign-in.
    ReauthRequired,
    /// The response was lost or could not be classified: keep the durable
    /// RotationPending marker. After a restart the old token is never used.
    ResultLost,
}

/// Accepted result of one calendar load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleCalendarCompletion {
    /// Complete success. An empty instance list is a valid empty snapshot.
    Stored { events: usize },
    /// Recorded failure. The previous snapshot survives, except for a
    /// confirmed access loss / missing calendar, which clears it.
    Failed { error: GoogleCalendarError },
}

// ---- persisted records and validation --------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredTime {
    secs: u64,
    nanos: u32,
}

impl StoredTime {
    fn new(time: SystemTime) -> Option<Self> {
        let elapsed = time.duration_since(UNIX_EPOCH).ok()?;
        let nanos = elapsed.subsec_nanos();
        if nanos >= 1_000_000_000 {
            return None;
        }
        Some(Self { secs: elapsed.as_secs(), nanos })
    }

    fn to_system_time(self) -> Option<SystemTime> {
        if self.nanos >= 1_000_000_000 {
            return None;
        }
        UNIX_EPOCH.checked_add(Duration::new(self.secs, self.nanos))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleTokenRecord {
    sub: GoogleSub,
    client_id: GoogleClientId,
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    granted_scopes: Vec<String>,
    issued_at: StoredTime,
}

impl GoogleTokenRecord {
    fn from_set(
        sub: &GoogleSub,
        client_id: &GoogleClientId,
        set: &GoogleTokenSet,
    ) -> Result<Self, &'static str> {
        // Round-trip through the one validated constructor: malformed token
        // values, scopes or lifetimes can never enter the envelope.
        GoogleTokenSet::from_stored(
            set.access_token().to_owned(),
            set.refresh_token().map(str::to_owned),
            set.expires_in(),
            set.granted_scopes().to_vec(),
            set.issued_at(),
        )
        .map_err(|_| "google token")?;
        let issued_at = StoredTime::new(set.issued_at()).ok_or("google time")?;
        Ok(Self {
            sub: sub.clone(),
            client_id: client_id.clone(),
            access_token: set.access_token().to_owned(),
            refresh_token: set.refresh_token().map(str::to_owned),
            expires_in: set.expires_in(),
            granted_scopes: set.granted_scopes().to_vec(),
            issued_at,
        })
    }

    /// Revalidate the stored token set and its client+sub binding through
    /// GoogleTokenSet::from_stored, then build GoogleBoundTokens.
    fn bound(
        &self,
        sub: &GoogleSub,
        client_id: &GoogleClientId,
    ) -> Result<GoogleBoundTokens, &'static str> {
        if &self.sub != sub || &self.client_id != client_id {
            return Err("google token binding");
        }
        let issued_at = self.issued_at.to_system_time().ok_or("google time")?;
        let set = GoogleTokenSet::from_stored(
            self.access_token.clone(),
            self.refresh_token.clone(),
            self.expires_in,
            self.granted_scopes.clone(),
            issued_at,
        )
        .map_err(|_| "google token")?;
        Ok(GoogleBoundTokens::new(
            GoogleTokenBinding::new(client_id.clone(), sub.clone()),
            set,
        ))
    }
}

impl fmt::Debug for GoogleTokenRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleTokenRecord")
            .field("sub", &"<redacted>")
            .field("client_id", &"<redacted>")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .field("granted_scopes", &self.granted_scopes.len())
            .field("issued_at", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleStyleRecord {
    color: [u8; 3],
    thickness: u8,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleWeekRecord {
    timezone: String,
    monday: String,
    start_utc: i64,
    end_utc: i64,
}

impl GoogleWeekRecord {
    fn from_week(week: &w_clock_calendar::CalendarWeek) -> Self {
        Self {
            timezone: week.timezone().name().to_owned(),
            monday: week.monday().format("%Y-%m-%d").to_string(),
            start_utc: week.start_utc().timestamp(),
            end_utc: week.end_utc().timestamp(),
        }
    }

    fn to_week(&self) -> Result<w_clock_calendar::CalendarWeek, &'static str> {
        let timezone: Tz = self.timezone.parse().map_err(|_| "google snapshot week")?;
        if timezone.name() != self.timezone {
            return Err("google snapshot week");
        }
        let monday = NaiveDate::parse_from_str(&self.monday, "%Y-%m-%d")
            .map_err(|_| "google snapshot week")?;
        if monday.format("%Y-%m-%d").to_string() != self.monday {
            return Err("google snapshot week");
        }
        let week = w_clock_calendar::CalendarWeek::from_monday(monday, timezone)
            .map_err(|_| "google snapshot week")?;
        if week.start_utc().timestamp() != self.start_utc
            || week.end_utc().timestamp() != self.end_utc
        {
            return Err("google snapshot week");
        }
        Ok(week)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum GoogleTimeRecord {
    Utc {
        start_seconds: i64,
        start_nanos: u32,
        end_seconds: i64,
        end_nanos: u32,
    },
    LocalDate {
        start_days: i32,
        end_days: i32,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleInstanceRecord {
    event_id: GoogleEventId,
    title: String,
    location: Option<String>,
    time: GoogleTimeRecord,
    transparent: bool,
    tentative: bool,
}

impl GoogleInstanceRecord {
    fn from_instance(instance: &GoogleDatedInstance) -> Self {
        let time = match &instance.time {
            GoogleInstanceTime::Utc { start, end } => GoogleTimeRecord::Utc {
                start_seconds: start.timestamp(),
                start_nanos: start.timestamp_subsec_nanos(),
                end_seconds: end.timestamp(),
                end_nanos: end.timestamp_subsec_nanos(),
            },
            GoogleInstanceTime::LocalDate { start_date, end_date } => GoogleTimeRecord::LocalDate {
                start_days: start_date.num_days_from_ce(),
                end_days: end_date.num_days_from_ce(),
            },
        };
        Self {
            event_id: instance.event_id.clone(),
            title: instance.title.clone(),
            location: instance.location.clone(),
            time,
            transparent: instance.transparent,
            tentative: instance.tentative,
        }
    }

    fn into_instance(self) -> Result<GoogleDatedInstance, &'static str> {
        if self.event_id.as_str().is_empty() {
            return Err("google event id");
        }
        let time = match self.time {
            GoogleTimeRecord::Utc {
                start_seconds,
                start_nanos,
                end_seconds,
                end_nanos,
            } => {
                if start_nanos >= 1_000_000_000 || end_nanos >= 1_000_000_000 {
                    return Err("google event time");
                }
                let start = DateTime::<Utc>::from_timestamp(start_seconds, start_nanos)
                    .ok_or("google event time")?;
                let end = DateTime::<Utc>::from_timestamp(end_seconds, end_nanos)
                    .ok_or("google event time")?;
                if end < start {
                    return Err("google event time");
                }
                GoogleInstanceTime::Utc { start, end }
            }
            GoogleTimeRecord::LocalDate { start_days, end_days } => {
                let start_date = NaiveDate::from_num_days_from_ce_opt(start_days)
                    .ok_or("google event time")?;
                let end_date = NaiveDate::from_num_days_from_ce_opt(end_days)
                    .ok_or("google event time")?;
                if end_date < start_date {
                    return Err("google event time");
                }
                GoogleInstanceTime::LocalDate { start_date, end_date }
            }
        };
        Ok(GoogleDatedInstance {
            event_id: self.event_id,
            title: self.title,
            location: self.location,
            time,
            transparent: self.transparent,
            tentative: self.tentative,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleSnapshotRecord {
    /// Ownership of this snapshot: the verified sub of the enclosing account
    /// and the calendar id of the enclosing list entry. A snapshot moved to
    /// another account or calendar is refused on load.
    sub: GoogleSub,
    calendar_id: GoogleCalendarId,
    week: GoogleWeekRecord,
    fetched_at: StoredTime,
    instances: Vec<GoogleInstanceRecord>,
}

impl GoogleSnapshotRecord {
    fn from_snapshot(
        snapshot: &GoogleSnapshot,
        sub: &GoogleSub,
        calendar_id: &GoogleCalendarId,
    ) -> Result<Self, &'static str> {
        let fetched_at = StoredTime::new(snapshot.fetched_at).ok_or("google time")?;
        Ok(Self {
            sub: sub.clone(),
            calendar_id: calendar_id.clone(),
            week: GoogleWeekRecord::from_week(&snapshot.week),
            fetched_at,
            instances: snapshot.instances.iter().map(GoogleInstanceRecord::from_instance).collect(),
        })
    }

    fn into_snapshot(
        self,
        sub: &GoogleSub,
        calendar_id: &GoogleCalendarId,
    ) -> Result<GoogleSnapshot, &'static str> {
        if &self.sub != sub || &self.calendar_id != calendar_id {
            return Err("google snapshot owner");
        }
        let week = self.week.to_week()?;
        let fetched_at = self.fetched_at.to_system_time().ok_or("google time")?;
        // GoogleSnapshot::new validates ids/times, rejects duplicates and
        // performs the single canonical sort.
        let instances = self
            .instances
            .into_iter()
            .map(GoogleInstanceRecord::into_instance)
            .collect::<Result<Vec<_>, &'static str>>()?;
        GoogleSnapshot::new(week, fetched_at, instances)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleCalendarRecord {
    id: GoogleCalendarId,
    display_name: Option<String>,
    access_role: String,
    hidden: bool,
    listed_selected: bool,
    primary: bool,
    deleted: bool,
    time_zone: Option<String>,
    selected: bool,
    visible: bool,
    style: GoogleStyleRecord,
    unfinished: bool,
    snapshot: Option<GoogleSnapshotRecord>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleAccountRecord {
    sub: GoogleSub,
    client_id: GoogleClientId,
    tokens: Option<GoogleTokenRecord>,
    auth_state: GoogleAuthState,
    paused: bool,
    interval_minutes: u32,
    deleting: bool,
    last_full_success: Option<StoredTime>,
    calendars: Vec<GoogleCalendarRecord>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GoogleStateRecord {
    accounts: Vec<GoogleAccountRecord>,
}

impl GoogleStateRecord {
    pub(super) fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }
}

fn parse_access_role(raw: &str) -> Option<GoogleAccessRole> {
    match raw {
        "freeBusyReader" => Some(GoogleAccessRole::FreeBusyReader),
        "reader" => Some(GoogleAccessRole::Reader),
        "writer" => Some(GoogleAccessRole::Writer),
        "owner" => Some(GoogleAccessRole::Owner),
        "unknown" => Some(GoogleAccessRole::Unknown),
        _ => None,
    }
}

fn check_instance(instance: &GoogleDatedInstance) -> Result<(), &'static str> {
    if instance.event_id.as_str().is_empty() {
        return Err("google event id");
    }
    match &instance.time {
        GoogleInstanceTime::Utc { start, end } => {
            if end < start {
                return Err("google event time");
            }
        }
        GoogleInstanceTime::LocalDate { start_date, end_date } => {
            if end_date < start_date {
                return Err("google event time");
            }
        }
    }
    Ok(())
}

impl GoogleStateRecord {
    pub(super) fn into_state(self) -> Result<GoogleState, &'static str> {
        let mut accounts: BTreeMap<GoogleAccountKey, GoogleAccountState> = BTreeMap::new();
        for record in self.accounts {
            if record.sub.as_str().is_empty() {
                return Err("google account");
            }
            if record.client_id.as_str().is_empty() {
                return Err("google client");
            }
            if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&record.interval_minutes) {
                return Err("google interval");
            }
            let tokens = match record.tokens {
                Some(tokens) => {
                    tokens.bound(&record.sub, &record.client_id)?;
                    Some(tokens)
                }
                None => None,
            };
            match (record.auth_state, &tokens) {
                (GoogleAuthState::LoginRequired, None) => {}
                (GoogleAuthState::LoginRequired, Some(_)) => return Err("google auth state"),
                (_, None) => return Err("google auth state"),
                (_, Some(_)) => {}
            }
            let mut seen = BTreeSet::new();
            let mut calendars = Vec::with_capacity(record.calendars.len());
            for calendar in record.calendars {
                if calendar.id.as_str().is_empty() {
                    return Err("google calendar id");
                }
                if !seen.insert(calendar.id.clone()) {
                    return Err("duplicate google calendar");
                }
                let access_role =
                    parse_access_role(&calendar.access_role).ok_or("google calendar role")?;
                CalendarStyle::new(calendar.style.color, calendar.style.thickness)
                    .validate()
                    .map_err(|_| "google calendar style")?;
                let snapshot = match calendar.snapshot {
                    Some(snapshot) => {
                        // A snapshot may exist only for a selected, readable
                        // calendar of an authorised, non-deleting account.
                        if record.deleting
                            || record.auth_state == GoogleAuthState::LoginRequired
                            || !calendar.selected
                            || calendar.deleted
                            || !access_role.can_read_events()
                        {
                            return Err("google snapshot state");
                        }
                        Some(snapshot.into_snapshot(&record.sub, &calendar.id)?)
                    }
                    None => None,
                };
                calendars.push(GoogleCalendarState {
                    id: calendar.id,
                    display_name: calendar.display_name,
                    access_role,
                    hidden: calendar.hidden,
                    listed_selected: calendar.listed_selected,
                    primary: calendar.primary,
                    deleted: calendar.deleted,
                    time_zone: calendar.time_zone,
                    selected: calendar.selected,
                    visible: calendar.visible,
                    style: CalendarStyle::new(calendar.style.color, calendar.style.thickness),
                    unfinished: calendar.unfinished,
                    snapshot,
                    active_refresh: None,
                });
            }
            let key = GoogleAccountKey::new(record.sub.clone());
            if accounts.contains_key(&key) {
                return Err("duplicate google account");
            }
            accounts.insert(
                key.clone(),
                GoogleAccountState {
                    account: key,
                    client_id: record.client_id,
                    auth_state: record.auth_state,
                    paused: record.paused,
                    interval_minutes: record.interval_minutes,
                    deleting: record.deleting,
                    last_full_success: match record.last_full_success {
                        Some(time) => Some(time.to_system_time().ok_or("google time")?),
                        None => None,
                    },
                    calendars,
                    tokens,
                    active_token_refresh: None,
                },
            );
        }
        Ok(GoogleState { accounts, next_serial: 1 })
    }
}

impl GoogleState {
    pub(super) fn to_record(&self) -> Result<GoogleStateRecord, &'static str> {
        let mut accounts = Vec::with_capacity(self.accounts.len());
        for (key, account) in &self.accounts {
            if key.sub().as_str().is_empty() || account.client_id.as_str().is_empty() {
                return Err("google account");
            }
            if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&account.interval_minutes) {
                return Err("google interval");
            }
            let mut calendars = Vec::with_capacity(account.calendars.len());
            for calendar in &account.calendars {
                if calendar.id.as_str().is_empty() {
                    return Err("google calendar id");
                }
                CalendarStyle::new(calendar.style.color, calendar.style.thickness)
                    .validate()
                    .map_err(|_| "google calendar style")?;
                let snapshot = match &calendar.snapshot {
                    Some(snapshot) => Some(GoogleSnapshotRecord::from_snapshot(
                        snapshot,
                        key.sub(),
                        &calendar.id,
                    )?),
                    None => None,
                };
                calendars.push(GoogleCalendarRecord {
                    id: calendar.id.clone(),
                    display_name: calendar.display_name.clone(),
                    access_role: calendar.access_role.as_str().to_owned(),
                    hidden: calendar.hidden,
                    listed_selected: calendar.listed_selected,
                    primary: calendar.primary,
                    deleted: calendar.deleted,
                    time_zone: calendar.time_zone.clone(),
                    selected: calendar.selected,
                    visible: calendar.visible,
                    style: GoogleStyleRecord {
                        color: calendar.style.color,
                        thickness: calendar.style.thickness,
                    },
                    unfinished: calendar.unfinished,
                    snapshot,
                });
            }
            accounts.push(GoogleAccountRecord {
                sub: key.sub().clone(),
                client_id: account.client_id.clone(),
                tokens: account.tokens.clone(),
                auth_state: account.auth_state,
                paused: account.paused,
                interval_minutes: account.interval_minutes,
                deleting: account.deleting,
                last_full_success: match account.last_full_success {
                    Some(time) => Some(StoredTime::new(time).ok_or("google time")?),
                    None => None,
                },
                calendars,
            });
        }
        Ok(GoogleStateRecord { accounts })
    }
}

// ---- CalendarVault Google operations --------------------------------------

fn find_calendar<'a>(
    account: &'a GoogleAccountState,
    calendar_id: &GoogleCalendarId,
) -> Result<&'a GoogleCalendarState, VaultError> {
    account
        .calendar(calendar_id)
        .ok_or(VaultError::UnknownGoogleCalendar)
}

fn find_calendar_mut<'a>(
    account: &'a mut GoogleAccountState,
    calendar_id: &GoogleCalendarId,
) -> Result<&'a mut GoogleCalendarState, VaultError> {
    account
        .calendars
        .iter_mut()
        .find(|calendar| &calendar.id == calendar_id)
        .ok_or(VaultError::UnknownGoogleCalendar)
}

impl CalendarVault {
    /// All Google accounts in stable sub order, including deletion tombstones.
    pub fn google_accounts(&self) -> Vec<&GoogleAccountState> {
        self.google.accounts.values().collect()
    }

    pub fn google_account(&self, account: &GoogleAccountKey) -> Option<&GoogleAccountState> {
        self.google.accounts.get(account)
    }

    pub fn google_calendar(&self, calendar: &GoogleCalendarKey) -> Option<&GoogleCalendarState> {
        self.google
            .accounts
            .get(calendar.account())?
            .calendar(calendar.calendar_id())
    }

    pub fn google_pending_deletions(&self) -> Vec<GoogleAccountKey> {
        self.google
            .accounts
            .iter()
            .filter(|(_, account)| account.deleting)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// The currently usable bound tokens of an active, non-deleting account.
    /// `None` covers RotationPending, LoginRequired, deleting and unknown.
    pub fn google_bound_tokens(&self, account: &GoogleAccountKey) -> Option<GoogleBoundTokens> {
        let state = self.google.accounts.get(account)?;
        if state.deleting || state.auth_state != GoogleAuthState::Active {
            return None;
        }
        state.tokens.as_ref()?.bound(account.sub(), &state.client_id).ok()
    }

    /// The saved style of one Google calendar, if the calendar exists.
    pub fn google_style(&self, calendar: &GoogleCalendarKey) -> Option<CalendarStyle> {
        self.google_calendar(calendar).map(|state| state.style)
    }

    /// The snapshot only when its exact week (zone + both UTC boundaries)
    /// matches.
    pub fn google_snapshot(
        &self,
        account: &GoogleAccountKey,
        calendar_id: &GoogleCalendarId,
        week: &w_clock_calendar::CalendarWeek,
    ) -> Option<&GoogleSnapshot> {
        self.google.accounts.get(account)?.snapshot(calendar_id, week)
    }

    /// Log in or refresh access: store the bound tokens and make the account
    /// Active. A second call with the same verified sub never duplicates the
    /// account; it keeps pause/interval, calendar selection, visibility,
    /// styles and snapshots. Success is returned only after the replacement
    /// was written.
    pub fn google_connect(
        &mut self,
        tokens: GoogleBoundTokens,
    ) -> Result<GoogleAccountKey, VaultError> {
        let binding = tokens.binding();
        let sub = binding.sub().clone();
        let client_id = binding.client_id().clone();
        if sub.as_str().is_empty() || client_id.as_str().is_empty() {
            return Err(VaultError::GoogleInvalid("google token binding"));
        }
        let record = GoogleTokenRecord::from_set(&sub, &client_id, tokens.tokens())
            .map_err(VaultError::GoogleInvalid)?;
        let key = GoogleAccountKey::new(sub.clone());
        let mut candidate = self.google.clone();
        if let Some(account) = candidate.accounts.get_mut(&key) {
            if account.deleting {
                return Err(VaultError::GoogleDeletionPending);
            }
            account.client_id = client_id;
            account.tokens = Some(record);
            account.auth_state = GoogleAuthState::Active;
            account.active_token_refresh = None;
            for calendar in &mut account.calendars {
                calendar.active_refresh = None;
            }
        } else {
            candidate.accounts.insert(
                key.clone(),
                GoogleAccountState {
                    account: key.clone(),
                    client_id,
                    auth_state: GoogleAuthState::Active,
                    paused: false,
                    interval_minutes: DEFAULT_INTERVAL_MINUTES,
                    deleting: false,
                    last_full_success: None,
                    calendars: Vec::new(),
                    tokens: Some(record),
                    active_token_refresh: None,
                },
            );
        }
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(key)
    }

    /// Persist the pause flag of a Google account.
    pub fn google_set_paused(
        &mut self,
        account: &GoogleAccountKey,
        paused: bool,
    ) -> Result<(), VaultError> {
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        if state.paused == paused {
            return Ok(());
        }
        let mut candidate = self.google.clone();
        candidate.accounts.get_mut(account).expect("checked above").paused = paused;
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(())
    }

    /// Persist the per-account interval in minutes (1..=1440). The default of
    /// a new account is 5 minutes.
    pub fn google_set_interval_minutes(
        &mut self,
        account: &GoogleAccountKey,
        minutes: u32,
    ) -> Result<(), VaultError> {
        if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&minutes) {
            return Err(VaultError::InvalidInterval(minutes));
        }
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        if state.interval_minutes == minutes {
            return Ok(());
        }
        let mut candidate = self.google.clone();
        candidate.accounts.get_mut(account).expect("checked above").interval_minutes = minutes;
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(())
    }

    /// Replace the Google calendar list from a complete calendarList read.
    /// Existing calendars keep selection, visibility, style, snapshot and
    /// unfinished flag; a new calendar starts unselected, visible, with the
    /// default style and no snapshot. Missing calendars disappear together
    /// with their snapshot/style. Outstanding calendar tickets become stale.
    /// If the replacement write fails, the incoming list is NOT confirmed,
    /// but snapshots made unavailable by the confirmed change (missing,
    /// deleted or non-event-reading calendars) are still cleared in memory,
    /// and a best-effort write persists only that hiding on the old list.
    /// If even that write fails, the usual envelope on disk can still hold
    /// those snapshots until a later successful write (restart limitation).
    pub fn google_install_calendars(
        &mut self,
        account: &GoogleAccountKey,
        calendars: Vec<GoogleCalendar>,
    ) -> Result<usize, VaultError> {
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        let mut incoming = BTreeMap::new();
        for calendar in calendars {
            if calendar.id.as_str().is_empty() {
                return Err(VaultError::GoogleInvalid("google calendar id"));
            }
            if incoming.insert(calendar.id.clone(), calendar).is_some() {
                return Err(VaultError::GoogleInvalid("duplicate google calendar"));
            }
        }
        // Which old calendar entries does the incoming list make unavailable?
        // These snapshots are hidden immediately even if the write of the
        // list itself fails; no other list field is confirmed in that case.
        let mut affected: BTreeSet<GoogleCalendarId> = state
            .calendars
            .iter()
            .filter(|calendar| !incoming.contains_key(&calendar.id))
            .map(|calendar| calendar.id.clone())
            .collect();
        for calendar in incoming.values() {
            if state.calendar(&calendar.id).is_some() && !calendar.can_read_events() {
                affected.insert(calendar.id.clone());
            }
        }
        let mut candidate = self.google.clone();
        let target = candidate.accounts.get_mut(account).expect("checked above");
        let previous: BTreeMap<GoogleCalendarId, GoogleCalendarState> = std::mem::take(
            &mut target.calendars,
        )
        .into_iter()
        .map(|calendar| (calendar.id.clone(), calendar))
        .collect();
        let mut next = Vec::with_capacity(incoming.len());
        for (id, calendar) in incoming {
            if let Some(mut saved) = previous.get(&id).cloned() {
                saved.display_name = calendar.display_name;
                saved.access_role = calendar.access_role;
                saved.hidden = calendar.hidden;
                saved.listed_selected = calendar.selected;
                saved.primary = calendar.primary;
                saved.deleted = calendar.deleted;
                saved.time_zone = calendar.time_zone;
                saved.active_refresh = None;
                if !saved.can_read_events() {
                    // A confirmed downgrade (deleted or a role that cannot
                    // read event details) hides the now-unavailable copy.
                    saved.snapshot = None;
                    saved.unfinished = false;
                }
                next.push(saved);
            } else {
                next.push(GoogleCalendarState {
                    id,
                    display_name: calendar.display_name,
                    access_role: calendar.access_role,
                    hidden: calendar.hidden,
                    listed_selected: calendar.selected,
                    primary: calendar.primary,
                    deleted: calendar.deleted,
                    time_zone: calendar.time_zone,
                    selected: false,
                    visible: true,
                    style: CalendarStyle::default(),
                    unfinished: false,
                    snapshot: None,
                    active_refresh: None,
                });
            }
        }
        target.calendars = next;
        if let Err(error) = self.save_with_google(&candidate) {
            let mut protective = self.google.clone();
            if let Some(target) = protective.accounts.get_mut(account) {
                for calendar in &mut target.calendars {
                    if affected.contains(&calendar.id) {
                        calendar.snapshot = None;
                        calendar.unfinished = false;
                        calendar.active_refresh = None;
                    }
                }
            }
            self.google = protective.clone();
            // Persist only the hiding, still with the OLD list metadata. This
            // second write is best-effort: the caller still gets the original
            // error and must not treat the incoming list as installed.
            let _ = self.save_with_google(&protective);
            return Err(error);
        }
        self.google = candidate;
        Ok(self.google.accounts.get(account).map_or(0, |account| account.calendars.len()))
    }

    /// Subscribe or unsubscribe one Google calendar. Deselecting clears its
    /// snapshot, unfinished flag and outstanding calendar ticket. Selection
    /// and visibility are independent.
    pub fn google_set_calendar_selected(
        &mut self,
        calendar: &GoogleCalendarKey,
        selected: bool,
    ) -> Result<(), VaultError> {
        let state = self
            .google
            .accounts
            .get(calendar.account())
            .ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        let current = find_calendar(state, calendar.calendar_id())?;
        if current.selected == selected {
            return Ok(());
        }
        let mut candidate = self.google.clone();
        let target = candidate
            .accounts
            .get_mut(calendar.account())
            .expect("checked above");
        let entry = find_calendar_mut(target, calendar.calendar_id())?;
        entry.selected = selected;
        entry.active_refresh = None;
        if !selected {
            entry.snapshot = None;
            entry.unfinished = false;
        }
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(())
    }

    /// Change only the display visibility of a Google calendar.
    pub fn google_set_calendar_visible(
        &mut self,
        calendar: &GoogleCalendarKey,
        visible: bool,
    ) -> Result<(), VaultError> {
        let state = self
            .google
            .accounts
            .get(calendar.account())
            .ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        let current = find_calendar(state, calendar.calendar_id())?;
        if current.visible == visible {
            return Ok(());
        }
        let mut candidate = self.google.clone();
        let target = candidate
            .accounts
            .get_mut(calendar.account())
            .expect("checked above");
        find_calendar_mut(target, calendar.calendar_id())?.visible = visible;
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(())
    }

    /// Persist the Google style (colour and 1..=16 thickness) of one calendar.
    pub fn google_set_calendar_style(
        &mut self,
        calendar: &GoogleCalendarKey,
        style: CalendarStyle,
    ) -> Result<(), VaultError> {
        style
            .validate()
            .map_err(|_| VaultError::GoogleInvalid("google calendar style"))?;
        let state = self
            .google
            .accounts
            .get(calendar.account())
            .ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        if find_calendar(state, calendar.calendar_id())?.style == style {
            return Ok(());
        }
        let mut candidate = self.google.clone();
        let target = candidate
            .accounts
            .get_mut(calendar.account())
            .expect("checked above");
        find_calendar_mut(target, calendar.calendar_id())?.style = style;
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(())
    }

    /// Set (or clear) the account's last full successful refresh time. Only
    /// the caller knows when ALL selected calendars of the account succeeded;
    /// a partial success must not call this.
    pub fn google_set_last_full_success(
        &mut self,
        account: &GoogleAccountKey,
        at: Option<SystemTime>,
    ) -> Result<(), VaultError> {
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        if let Some(time) = at {
            if StoredTime::new(time).is_none() {
                return Err(VaultError::GoogleInvalid("google time"));
            }
        }
        if state.last_full_success == at {
            return Ok(());
        }
        let mut candidate = self.google.clone();
        candidate.accounts.get_mut(account).expect("checked above").last_full_success = at;
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(())
    }

    /// Drop only one calendar's snapshot (for example after a confirmed
    /// access loss). The calendar entry, its selection and style stay.
    pub fn google_clear_snapshot(
        &mut self,
        account: &GoogleAccountKey,
        calendar_id: &GoogleCalendarId,
    ) -> Result<bool, VaultError> {
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        let calendar = find_calendar(state, calendar_id)?;
        if calendar.snapshot.is_none() && !calendar.unfinished && calendar.active_refresh.is_none() {
            return Ok(false);
        }
        let mut candidate = self.google.clone();
        let target = candidate.accounts.get_mut(account).expect("checked above");
        let entry = find_calendar_mut(target, calendar_id)?;
        entry.snapshot = None;
        entry.unfinished = false;
        entry.active_refresh = None;
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(true)
    }

    /// Begin one token refresh: persist the durable RotationPending marker
    /// before anything is sent, then return the ticket and the old bound
    /// tokens to hand to GoogleOAuth::refresh. No ticket is issued when the
    /// marker could not be written.
    pub fn begin_google_token_refresh(
        &mut self,
        account: &GoogleAccountKey,
    ) -> Result<(GoogleTokenRefreshTicket, GoogleBoundTokens), VaultError> {
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        if state.auth_state != GoogleAuthState::Active {
            return Err(VaultError::GoogleLoginRequired);
        }
        let bound = state
            .tokens
            .as_ref()
            .ok_or(VaultError::GoogleLoginRequired)?
            .bound(account.sub(), &state.client_id)
            .map_err(|_| VaultError::GoogleInvalid("google token"))?;
        let mut candidate = self.google.clone();
        let serial = candidate.take_serial();
        let target = candidate.accounts.get_mut(account).expect("checked above");
        target.auth_state = GoogleAuthState::RotationPending;
        target.active_token_refresh = Some(serial);
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok((
            GoogleTokenRefreshTicket { account: account.clone(), serial },
            bound,
        ))
    }

    fn clear_google_snapshots(account: &mut GoogleAccountState) {
        for calendar in &mut account.calendars {
            calendar.snapshot = None;
            calendar.unfinished = false;
            calendar.active_refresh = None;
        }
        account.active_token_refresh = None;
    }

    /// Record the accepted outcome of a token refresh issued by
    /// begin_google_token_refresh.
    ///
    /// * Refreshed: the binding must equal this account's client id + sub; the
    ///   new tokens are published only after the write succeeds. A failed
    ///   write leaves the durable RotationPending marker, so the old refresh
    ///   token is never reused after a restart.
    /// * TemporaryFailure: proven no rotation -> clear the marker and keep the
    ///   old tokens Active (the in-memory state is restored even if the write
    ///   fails; the file still keeps the marker until persist succeeds).
    /// * ReauthRequired: LoginRequired, all tokens and snapshots are removed.
    /// * ResultLost: no new token is stored; RotationPending remains durable
    ///   and the account is blocked until a new sign-in.
    pub fn complete_google_token_refresh(
        &mut self,
        ticket: GoogleTokenRefreshTicket,
        outcome: GoogleTokenRefreshOutcome,
    ) -> Result<(), VaultError> {
        let current = self
            .google
            .accounts
            .get(&ticket.account)
            .ok_or(VaultError::GoogleStaleTicket)?;
        if current.auth_state != GoogleAuthState::RotationPending
            || current.active_token_refresh != Some(ticket.serial)
        {
            return Err(VaultError::GoogleStaleTicket);
        }
        match outcome {
            GoogleTokenRefreshOutcome::Refreshed(tokens) => {
                let binding = tokens.binding();
                if binding.sub() != ticket.account.sub()
                    || binding.client_id() != &current.client_id
                {
                    return Err(VaultError::GoogleTokenBinding);
                }
                let record = GoogleTokenRecord::from_set(
                    &ticket.account.sub().clone(),
                    &current.client_id.clone(),
                    tokens.tokens(),
                )
                .map_err(VaultError::GoogleInvalid)?;
                let mut candidate = self.google.clone();
                let target = candidate.accounts.get_mut(&ticket.account).expect("checked above");
                target.tokens = Some(record);
                target.auth_state = GoogleAuthState::Active;
                target.active_token_refresh = None;
                self.save_with_google(&candidate)?;
                self.google = candidate;
                Ok(())
            }
            GoogleTokenRefreshOutcome::TemporaryFailure => {
                let mut candidate = self.google.clone();
                let target = candidate.accounts.get_mut(&ticket.account).expect("checked above");
                target.auth_state = GoogleAuthState::Active;
                target.active_token_refresh = None;
                if let Err(error) = self.save_with_google(&candidate) {
                    // Proven temporary failure without rotation: keep the
                    // working token in memory; persist() can retry the write.
                    self.google = candidate;
                    return Err(error);
                }
                self.google = candidate;
                Ok(())
            }
            GoogleTokenRefreshOutcome::ReauthRequired => {
                let mut candidate = self.google.clone();
                let target = candidate.accounts.get_mut(&ticket.account).expect("checked above");
                target.auth_state = GoogleAuthState::LoginRequired;
                target.tokens = None;
                Self::clear_google_snapshots(target);
                if let Err(error) = self.save_with_google(&candidate) {
                    // Protective effect applies even when the write failed:
                    // invalid access must not stay visible.
                    self.google = candidate;
                    return Err(error);
                }
                self.google = candidate;
                Ok(())
            }
            GoogleTokenRefreshOutcome::ResultLost => {
                let mut candidate = self.google.clone();
                let target = candidate.accounts.get_mut(&ticket.account).expect("checked above");
                // RotationPending is already durable from begin; the ticket is
                // consumed and no old token may be reused.
                target.active_token_refresh = None;
                self.google = candidate;
                Ok(())
            }
        }
    }

    /// Require a new sign-in without an in-flight refresh ticket (for example
    /// a second 401 after a successful refresh, or invalid_grant observed
    /// outside a refresh). Token access and all snapshots are hidden at once;
    /// the durable change is still reported as an error if its write failed.
    pub fn google_mark_login_required(
        &mut self,
        account: &GoogleAccountKey,
    ) -> Result<(), VaultError> {
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        let mut candidate = self.google.clone();
        let target = candidate.accounts.get_mut(account).expect("checked above");
        target.auth_state = GoogleAuthState::LoginRequired;
        target.tokens = None;
        Self::clear_google_snapshots(target);
        match self.save_with_google(&candidate) {
            Ok(()) => {
                self.google = candidate;
                Ok(())
            }
            Err(error) => {
                self.google = candidate;
                Err(error)
            }
        }
    }

    /// Begin one calendar load: persist this calendar's unfinished marker and
    /// ticket before any network call. Requires an active account and a
    /// selected, readable calendar.
    pub fn begin_google_calendar_refresh(
        &mut self,
        account: &GoogleAccountKey,
        calendar_id: &GoogleCalendarId,
        week: &w_clock_calendar::CalendarWeek,
    ) -> Result<GoogleCalendarRefreshTicket, VaultError> {
        let state = self.google.accounts.get(account).ok_or(VaultError::UnknownGoogleAccount)?;
        if state.deleting {
            return Err(VaultError::GoogleDeletionPending);
        }
        if state.auth_state != GoogleAuthState::Active {
            return Err(VaultError::GoogleLoginRequired);
        }
        let calendar = find_calendar(state, calendar_id)?;
        if !calendar.selected {
            return Err(VaultError::GoogleInvalid("google calendar not selected"));
        }
        if !calendar.can_read_events() {
            return Err(VaultError::GoogleInvalid("google calendar not readable"));
        }
        let mut candidate = self.google.clone();
        let serial = candidate.take_serial();
        let target = candidate.accounts.get_mut(account).expect("checked above");
        let entry = find_calendar_mut(target, calendar_id)?;
        entry.unfinished = true;
        entry.active_refresh = Some(serial);
        // The ticket carries the verified week by value.
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(GoogleCalendarRefreshTicket {
            account: account.clone(),
            calendar_id: calendar_id.clone(),
            week: *week,
            serial,
        })
    }

    /// Apply the accepted outcome of a calendar load.
    ///
    /// A complete success (including an empty list) replaces the snapshot and
    /// clears the unfinished marker in the same replacement. A failure keeps
    /// the old snapshot, except AccessLost / NotFound which confirm that the
    /// data is no longer available and clear this calendar's snapshot. Any
    /// write failure never publishes a new success; the unfinished marker
    /// stays in that case. A stale ticket changes nothing.
    pub fn complete_google_calendar_refresh(
        &mut self,
        ticket: GoogleCalendarRefreshTicket,
        outcome: Result<Vec<GoogleDatedInstance>, GoogleCalendarError>,
        now: SystemTime,
    ) -> Result<GoogleCalendarCompletion, VaultError> {
        let current = self
            .google
            .accounts
            .get(&ticket.account)
            .ok_or(VaultError::GoogleStaleTicket)?;
        let calendar = find_calendar(current, &ticket.calendar_id)
            .map_err(|_| VaultError::GoogleStaleTicket)?;
        if calendar.active_refresh != Some(ticket.serial) {
            return Err(VaultError::GoogleStaleTicket);
        }
        match outcome {
            Ok(instances) => {
                let snapshot = GoogleSnapshot::new(ticket.week, now, instances)
                    .map_err(VaultError::GoogleInvalid)?;
                let events = snapshot.instances.len();
                let mut candidate = self.google.clone();
                let target = candidate.accounts.get_mut(&ticket.account).expect("checked above");
                let entry = find_calendar_mut(target, &ticket.calendar_id)?;
                entry.snapshot = Some(snapshot);
                entry.unfinished = false;
                entry.active_refresh = None;
                self.save_with_google(&candidate)?;
                self.google = candidate;
                Ok(GoogleCalendarCompletion::Stored { events })
            }
            Err(error) => {
                let protective = matches!(
                    error,
                    GoogleCalendarError::AccessLost | GoogleCalendarError::NotFound
                );
                let mut candidate = self.google.clone();
                let target = candidate.accounts.get_mut(&ticket.account).expect("checked above");
                let entry = find_calendar_mut(target, &ticket.calendar_id)?;
                if protective {
                    entry.snapshot = None;
                }
                entry.unfinished = false;
                entry.active_refresh = None;
                let completion = GoogleCalendarCompletion::Failed { error };
                match self.save_with_google(&candidate) {
                    Ok(()) => {
                        self.google = candidate;
                        Ok(completion)
                    }
                    Err(save_error) => {
                        // The accepted failure (and its protective hide) is
                        // applied in memory; persist() can retry the write.
                        self.google = candidate;
                        Err(save_error)
                    }
                }
            }
        }
    }

    /// Invalidate every outstanding Google ticket of one account. Used when
    /// the week or zone changes, on sleep/wake or on cancellation. Snapshots,
    /// selection and settings are untouched.
    pub fn google_invalidate_requests(
        &mut self,
        account: &GoogleAccountKey,
    ) -> Result<(), VaultError> {
        let state = self.google.accounts.get_mut(account).ok_or(VaultError::UnknownGoogleAccount)?;
        state.active_token_refresh = None;
        for calendar in &mut state.calendars {
            calendar.active_refresh = None;
        }
        Ok(())
    }

    /// Local-only disconnect with a durable deletion tombstone. No network
    /// request is made and no Google permission of any other application is
    /// revoked. The account is hidden immediately (tokens removed, snapshots
    /// cleared); Ok is returned only after the final envelope without the
    /// account was written. A failed write leaves a retryable tombstone.
    pub fn google_disconnect(&mut self, account: &GoogleAccountKey) -> Result<(), VaultError> {
        match self.google.accounts.get(account) {
            None => return Err(VaultError::UnknownGoogleAccount),
            Some(state) if state.deleting => return self.google_retry_disconnect(account),
            Some(_) => {}
        }
        let mut candidate = self.google.clone();
        let target = candidate.accounts.get_mut(account).expect("checked above");
        target.deleting = true;
        target.auth_state = GoogleAuthState::LoginRequired;
        target.tokens = None;
        Self::clear_google_snapshots(target);
        if let Err(error) = self.save_with_google(&candidate) {
            self.google = candidate;
            return Err(error);
        }
        self.google = candidate;
        self.finish_google_deletion(account)
    }

    /// Retry a Google disconnect that was left pending by a failed write.
    pub fn google_retry_disconnect(
        &mut self,
        account: &GoogleAccountKey,
    ) -> Result<(), VaultError> {
        match self.google.accounts.get(account) {
            Some(state) if state.deleting => self.finish_google_deletion(account),
            Some(_) => Err(VaultError::GoogleNotDeleting),
            None => Err(VaultError::UnknownGoogleAccount),
        }
    }

    fn finish_google_deletion(&mut self, account: &GoogleAccountKey) -> Result<(), VaultError> {
        let mut candidate = self.google.clone();
        if candidate.accounts.remove(account).is_none() {
            return Err(VaultError::UnknownGoogleAccount);
        }
        self.save_with_google(&candidate)?;
        self.google = candidate;
        Ok(())
    }
}
