//! In-memory per-profile calendar selection and one complete snapshot per collection.
//!
//! The store keeps only state derived from user actions plus the last complete
//! calendar-query answer for each selected collection. It never performs file
//! or network I/O by itself: callers obtain an opaque refresh ticket, run the
//! query through the transport seam and hand the typed outcome back.
//!
//! A ticket is created only by `begin_refresh` or `begin_discovery` and
//! binds the caller to this store instance, profile, access generation and
//! the latest request of its kind. Changing the selected week, changing a
//! selection, logging in again or logging out makes older tickets stale, so a
//! late answer (or late error) cannot change a snapshot, the calendar list,
//! a recorded error or the Retry-After gate.
//
// START_MODULE_CONTRACT
//   PURPOSE: Own per-profile accounts, full calendar lists, selection/visibility and the last complete in-memory snapshot per collection.
//   SCOPE: Login/logout, discovery installation, selection/generation, opaque refresh tickets, Retry-After gating and stale-answer rejection. No I/O.
//   DEPENDS: none
//   LINKS: M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarStore - in-memory accounts, full lists, selection, visibility, week and snapshots.
//   ProfileId / Provider - opaque profile selector and the fixed provider marker.
//   CalendarStore::profile_login - normalized account identity for the stable provider+login key.
//   CalendarStore::clear_snapshots - drop the cached snapshots of one profile after an unfinished cycle.
//   SnapshotKey - provider, profile, principal, href and the full local-week key.
//   StoredSnapshot - last complete result for one collection and its fetch time.
//   RefreshTicket - opaque one-shot capability for one collection/week request.
//   RefreshCompletion - accepted stored/empty success or accepted typed failure.
//   DiscoveryTicket / DiscoveryCompletion - opaque list request and accepted outcome.
//   CalendarInfo - list entry with separate selection and visibility flags.
//   StoreError - safe, typed failures of the in-memory store.
// END_MODULE_MAP

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use url::Url;

use crate::discovery::{Credentials, YandexDav, YandexDiscovery};
use crate::error::{CalendarError, UrlRejection};
use crate::href::validate_yandex_url;
use crate::ical::CalendarEvent;
use crate::query::CalendarQueryResult;
use crate::transport::{RetryAfter, Transport};
use crate::week::CalendarWeek;

static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);

/// Calendar provider named in every snapshot key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Yandex,
}

impl Provider {
    /// Stable provider name for external keys and diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yandex => "yandex",
        }
    }
}

/// Opaque handle of one logged-in profile. It is not an email address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProfileId(pub(crate) u64);

impl ProfileId {
    /// Opaque numeric identity, useful for maps outside the store.
    pub fn get(self) -> u64 {
        self.0
    }
}

/// Complete snapshot key: provider, profile, principal, collection href and the
/// local week (Monday, IANA zone and both real UTC boundaries).
#[derive(Clone, PartialEq, Eq)]
pub struct SnapshotKey {
    pub(crate) provider: Provider,
    pub(crate) profile: ProfileId,
    pub(crate) principal: Url,
    pub(crate) href: Url,
    pub(crate) week: CalendarWeek,
}

impl SnapshotKey {
    pub fn provider(&self) -> Provider {
        self.provider
    }

    pub fn profile(&self) -> ProfileId {
        self.profile
    }

    pub fn principal(&self) -> &Url {
        &self.principal
    }

    pub fn href(&self) -> &Url {
        &self.href
    }

    pub fn week(&self) -> &CalendarWeek {
        &self.week
    }
}

impl fmt::Debug for SnapshotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotKey")
            .field("provider", &self.provider)
            .field("profile", &self.profile)
            .field("principal", &"<redacted>")
            .field("href", &"<redacted>")
            .field("week", &"<redacted>")
            .finish()
    }
}

/// One last complete answer for one collection. It is handed out only when the
/// requested week matches its key exactly.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredSnapshot {
    pub(crate) key: SnapshotKey,
    pub(crate) events: Vec<CalendarEvent>,
    pub(crate) fetched_at: SystemTime,
}

impl StoredSnapshot {
    pub fn key(&self) -> &SnapshotKey {
        &self.key
    }

    pub fn events(&self) -> &[CalendarEvent] {
        &self.events
    }

    /// Local clock value supplied to the successful completion call.
    pub fn fetched_at(&self) -> SystemTime {
        self.fetched_at
    }

    /// Age at `now`; `None` only if the supplied clock is earlier than the fetch.
    pub fn age(&self, now: SystemTime) -> Option<Duration> {
        now.duration_since(self.fetched_at).ok()
    }
}

impl fmt::Debug for StoredSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSnapshot")
            .field("key", &self.key)
            .field("events", &self.events.len())
            .field("fetched_at", &"<redacted>")
            .finish()
    }
}

/// Opaque one-shot refresh ticket. Fields are private and it is not `Clone`:
/// only `CalendarStore::begin_refresh` can create a value that binds the
/// store, profile, principal, collection href, week, generation and the
/// latest request for that collection.
pub struct RefreshTicket {
    store_id: u64,
    key: SnapshotKey,
    generation: u64,
    serial: u64,
}

impl RefreshTicket {
    pub fn profile(&self) -> ProfileId {
        self.key.profile()
    }

    pub fn href(&self) -> &Url {
        self.key.href()
    }

    pub fn week(&self) -> &CalendarWeek {
        self.key.week()
    }

    /// Access generation at the moment the ticket was issued.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl fmt::Debug for RefreshTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RefreshTicket")
            .field("profile", &self.key.profile())
            .field("generation", &self.generation)
            .field("href", &"<redacted>")
            .field("week", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// Opaque one-shot capability for one full calendar-list discovery request.
/// Fields are private and it is not `Clone`: only `CalendarStore::begin_discovery`
/// can bind the store, the profile, the access generation and the latest
/// discovery serial.
pub struct DiscoveryTicket {
    store_id: u64,
    profile: ProfileId,
    generation: u64,
    serial: u64,
}

impl DiscoveryTicket {
    pub fn profile(&self) -> ProfileId {
        self.profile
    }

    /// Access generation at the moment the ticket was issued.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl fmt::Debug for DiscoveryTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscoveryTicket")
            .field("profile", &self.profile)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// What an accepted completion did. An error outcome is accepted only for the
/// current ticket; its typed error is then also kept in the collection info.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshCompletion {
    /// A complete success replaced the snapshot (an empty event list is a
    /// valid complete snapshot and clears the old events).
    Stored { events: usize },
    /// An error was accepted and recorded. The previous snapshot survives
    /// unless the error hid the account (401) or collection (403).
    Failed { error: CalendarError },
}

impl RefreshCompletion {
    pub fn error(&self) -> Option<&CalendarError> {
        match self {
            Self::Failed { error } => Some(error),
            Self::Stored { .. } => None,
        }
    }
}

/// What an accepted discovery ticket did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryCompletion {
    /// A complete list was installed. Survivors keep their selection,
    /// visibility, snapshot and error state; absent hrefs disappear.
    Installed { calendars: usize },
    /// A typed discovery failure was accepted for the current ticket. Only
    /// 401 and 429/503 change account state, with the same rules as refresh.
    Failed { error: CalendarError },
}

impl DiscoveryCompletion {
    pub fn error(&self) -> Option<&CalendarError> {
        match self {
            Self::Failed { error } => Some(error),
            Self::Installed { .. } => None,
        }
    }
}

/// One list entry. Selection (whether the calendar is subscribed/fetched) and
/// visibility (whether the UI shows it) are deliberately independent flags.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarInfo {
    pub href: Url,
    pub display_name: Option<String>,
    pub selected: bool,
    pub visible: bool,
    /// A 403 for this collection hides only this collection until a successful
    /// refresh. A new login neither clears this flag nor restores the snapshot
    /// deleted by the 403.
    pub forbidden: bool,
    /// Whether any stored snapshot (possibly for another week) exists.
    pub has_snapshot: bool,
    /// Most recent accepted error for this collection, if any.
    pub last_error: Option<CalendarError>,
}

impl fmt::Debug for CalendarInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarInfo")
            .field("href", &"<redacted>")
            .field("display_name", &self.display_name.as_ref().map(|_| "<redacted>"))
            .field("selected", &self.selected)
            .field("visible", &self.visible)
            .field("forbidden", &self.forbidden)
            .field("has_snapshot", &self.has_snapshot)
            .field("last_error", &self.last_error)
            .finish()
    }
}

/// Safe failures of the in-memory store. No variant carries a URL, address or
/// calendar name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    UnknownProfile,
    /// The account must log in again after a 401; no ticket is issued.
    Unauthorized,
    UnknownCollection,
    /// The collection exists but is not selected for fetching.
    NotSelected,
    /// The ticket belongs to another store, older generation (login, selection
    /// or week change), older request or a collection that is no longer
    /// present/selected.
    StaleTicket,
    /// A success outcome carried a result for a week other than the ticket's.
    WeekMismatch,
    /// The account is inside a server Retry-After window.
    RateLimited {
        status: u16,
        retry_after: Option<RetryAfter>,
    },
    InvalidUrl(UrlRejection),
    /// A store export failed validation: malformed or inconsistent state.
    /// The static label names only a category, never account or event data.
    InvalidState(&'static str),
    /// A store export carries a version this build does not understand.
    UnsupportedStateVersion(u32),
}

impl StoreError {
    /// The typed Retry-After hint when this is a rate-limit refusal.
    pub fn retry_after(&self) -> Option<RetryAfter> {
        match self {
            Self::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProfile => f.write_str("unknown profile"),
            Self::Unauthorized => f.write_str("authentication required"),
            Self::UnknownCollection => f.write_str("unknown calendar collection"),
            Self::NotSelected => f.write_str("calendar collection is not selected"),
            Self::StaleTicket => f.write_str("stale ticket"),
            Self::WeekMismatch => f.write_str("refresh result is for another week"),
            Self::RateLimited { status, .. } => write!(f, "rate limited (HTTP {status})"),
            Self::InvalidUrl(reason) => write!(f, "URL rejected: {reason}"),
            Self::InvalidState(reason) => write!(f, "invalid stored state: {reason}"),
            Self::UnsupportedStateVersion(version) => {
                write!(f, "unsupported stored state version {version}")
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<UrlRejection> for StoreError {
    fn from(reason: UrlRejection) -> Self {
        Self::InvalidUrl(reason)
    }
}

#[derive(Clone)]
pub(crate) struct CollectionState {
    pub(crate) href: Url,
    pub(crate) display_name: Option<String>,
    pub(crate) selected: bool,
    pub(crate) visible: bool,
    pub(crate) forbidden: bool,
    pub(crate) snapshot: Option<StoredSnapshot>,
    pub(crate) last_error: Option<CalendarError>,
    /// Serial of the only currently valid refresh request for this collection.
    pub(crate) active: Option<u64>,
}

#[derive(Clone)]
pub(crate) struct ProfileState {
    pub(crate) id: ProfileId,
    pub(crate) identity: String,
    pub(crate) credentials: Credentials,
    pub(crate) generation: u64,
    pub(crate) authorized: bool,
    pub(crate) principal: Option<Url>,
    pub(crate) collections: Vec<CollectionState>,
    /// Week most recently chosen through `set_week` or `begin_refresh`.
    pub(crate) week: Option<CalendarWeek>,
    /// Serial of the only currently valid discovery request for this profile.
    pub(crate) active_discovery: Option<u64>,
    pub(crate) retry_until: Option<SystemTime>,
    pub(crate) retry_status: Option<u16>,
}

/// In-memory owner of accounts, selection and snapshots.
///
/// The store performs no write and no network I/O. A transport is retained
/// only so `client` can build the ordinary `YandexDav` client for a profile.
///
/// A clone is an exact in-memory snapshot: it keeps the store identity,
/// access generations and the validity of outstanding tickets. It exists so
/// a caller that owns the store (M-CALENDAR-SYNC) can stage a change and
/// publish it only after the durable write succeeded; do not issue tickets
/// on two copies at once.
#[derive(Clone)]
pub struct CalendarStore {
    store_id: u64,
    transport: Arc<dyn Transport>,
    pub(crate) next_profile: u64,
    next_ticket: u64,
    next_discovery: u64,
    pub(crate) profiles: Vec<ProfileState>,
}

impl fmt::Debug for CalendarStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarStore")
            .field("profiles", &self.profiles.len())
            .finish_non_exhaustive()
    }
}

impl CalendarStore {
    /// Create an empty in-memory store over the given transport seam.
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            store_id: NEXT_STORE_ID.fetch_add(1, Ordering::Relaxed),
            transport,
            next_profile: 1,
            next_ticket: 1,
            next_discovery: 1,
            profiles: Vec::new(),
        }
    }

    /// Log in or refresh the access of an already known profile.
    ///
    /// The account identity is the credentials' normalized login address, so
    /// logging in again returns the same `ProfileId` and never adds a second
    /// account. Every login starts a new access generation: tickets issued
    /// before it are stale. The last snapshots survive unless access was lost
    /// (a 401 deletes them); re-login does not clear a 403 flag or last_error
    /// before a successful refresh confirms access again.
    pub fn login(&mut self, credentials: Credentials) -> ProfileId {
        let identity = credentials.username().to_lowercase();
        if let Some(profile) = self.profiles.iter_mut().find(|p| p.identity == identity) {
            profile.credentials = credentials;
            profile.authorized = true;
            // Re-login refreshes access; it must not bypass a server Retry-After.
            invalidate(profile);
            return profile.id;
        }

        let id = ProfileId(self.next_profile);
        self.next_profile = self.next_profile.wrapping_add(1);
        self.profiles.push(ProfileState {
            id,
            identity,
            credentials,
            generation: 1,
            authorized: true,
            principal: None,
            collections: Vec::new(),
            week: None,
            active_discovery: None,
            retry_until: None,
            retry_status: None,
        });
        id
    }

    /// Disconnect a profile and drop all its in-memory data. Tickets from this
    /// profile, including one for a later login with the same address, stay
    /// stale because a new login gets a new `ProfileId`.
    pub fn logout(&mut self, profile: ProfileId) -> bool {
        let Some(index) = self.profiles.iter().position(|p| p.id == profile) else {
            return false;
        };
        self.profiles.remove(index);
        true
    }

    /// Profiles in login order. An unauthorized profile stays listed so the
    /// caller can offer a new login; its data is hidden until then.
    pub fn profiles(&self) -> Vec<ProfileId> {
        self.profiles.iter().map(|p| p.id).collect()
    }

    /// Normalized login (the account identity) of a profile.
    ///
    /// Together with the fixed provider it is the stable storage key for
    /// per-profile settings; it must never be replaced by the transient
    /// `ProfileId`, which is assigned again on import.
    pub fn profile_login(&self, profile: ProfileId) -> Result<&str, StoreError> {
        self.profile(profile).map(|profile| profile.identity.as_str())
    }

    /// Principal URL discovered for a profile, if any. It is the owner binding
    /// used by the separate per-calendar appearance store; a changed principal
    /// is a different owner and must not inherit an old style.
    pub fn profile_principal(&self, profile: ProfileId) -> Result<Option<&Url>, StoreError> {
        self.profile(profile).map(|profile| profile.principal.as_ref())
    }

    /// Drop every cached snapshot of one profile and return how many were
    /// removed. Authorization, forbidden flags, selection, visibility,
    /// last errors, the chosen week and Retry-After gates stay unchanged.
    ///
    /// Used by recovery of an unfinished network cycle: old data of the
    /// affected account must not be shown until every collection is checked.
    pub fn clear_snapshots(&mut self, profile: ProfileId) -> Result<usize, StoreError> {
        let profile = self.profile_mut(profile)?;
        let mut cleared = 0;
        for collection in &mut profile.collections {
            if collection.snapshot.take().is_some() {
                cleared += 1;
            }
        }
        Ok(cleared)
    }

    /// Whether access is currently usable. After a 401 this is `false` until
    /// the same profile logs in again.
    pub fn is_authorized(&self, profile: ProfileId) -> Result<bool, StoreError> {
        self.profile(profile).map(|p| p.authorized)
    }

    /// Build the ordinary discovery/query client for the profile.
    pub fn client(&self, profile: ProfileId) -> Result<YandexDav, StoreError> {
        let profile = self.profile(profile)?;
        if !profile.authorized {
            return Err(StoreError::Unauthorized);
        }
        Ok(YandexDav::new(
            self.transport.clone(),
            profile.credentials.clone(),
        ))
    }

    /// Begin the one current discovery request for the profile.
    ///
    /// Like `begin_refresh` it refuses to issue a ticket inside an account
    /// Retry-After window. A newer discovery request supersedes this one; a
    /// login, a selection change, a week change or a logout makes it stale
    /// through the access generation.
    pub fn begin_discovery(
        &mut self,
        profile: ProfileId,
        now: SystemTime,
    ) -> Result<DiscoveryTicket, StoreError> {
        let serial = self.next_discovery;
        let profile = self.profile_mut(profile)?;
        if !profile.authorized {
            return Err(StoreError::Unauthorized);
        }
        clear_expired_retry(profile, now);
        if let Some(until) = profile.retry_until {
            return Err(StoreError::RateLimited {
                status: profile.retry_status.unwrap_or(429),
                retry_after: Some(RetryAfter::DateTime(until)),
            });
        }
        let profile_id = profile.id;
        let generation = profile.generation;
        profile.active_discovery = Some(serial);
        self.next_discovery = serial.wrapping_add(1);
        Ok(DiscoveryTicket {
            store_id: self.store_id,
            profile: profile_id,
            generation,
            serial,
        })
    }

    /// Apply the outcome of the currently valid discovery ticket.
    ///
    /// A stale ticket returns `StoreError::StaleTicket` and changes nothing.
    /// An accepted success replaces the full list (absent collections vanish
    /// with their snapshots; surviving hrefs of the same principal keep
    /// selection, visibility, snapshot and error state). A changed principal
    /// is a different owner: all old collection state is discarded and the
    /// new list starts from defaults, even for equal hrefs. An accepted 401
    /// hides the account and deletes all of its snapshots; 429/503 extend,
    /// never shorten, the account Retry-After window. Other valid errors
    /// change no access or snapshot state.
    pub fn complete_discovery(
        &mut self,
        ticket: DiscoveryTicket,
        outcome: Result<YandexDiscovery, CalendarError>,
        now: SystemTime,
    ) -> Result<DiscoveryCompletion, StoreError> {
        if ticket.store_id != self.store_id {
            return Err(StoreError::StaleTicket);
        }
        let profile = self
            .profiles
            .iter_mut()
            .find(|p| p.id == ticket.profile)
            .ok_or(StoreError::StaleTicket)?;
        if profile.generation != ticket.generation
            || profile.active_discovery != Some(ticket.serial)
        {
            return Err(StoreError::StaleTicket);
        }
        profile.active_discovery = None;
        match outcome {
            Ok(discovery) => {
                validate_discovery(&discovery)?;
                let calendars = apply_discovery(profile, &discovery);
                Ok(DiscoveryCompletion::Installed { calendars })
            }
            Err(error) => {
                apply_profile_failure(profile, &error, now);
                Ok(DiscoveryCompletion::Failed { error })
            }
        }
    }

    /// Choose the local week without any network or transport call.
    ///
    /// A change of week starts a new access generation, so every outstanding
    /// refresh ticket of every collection (and any discovery ticket) of this
    /// profile becomes stale. Stored snapshots are kept: they remain keyed to
    /// their own week and are returned only for that exact week.
    pub fn set_week(
        &mut self,
        profile: ProfileId,
        week: &CalendarWeek,
    ) -> Result<(), StoreError> {
        let profile = self.profile_mut(profile)?;
        if profile.week.as_ref() != Some(week) {
            profile.week = Some(*week);
            invalidate(profile);
        }
        Ok(())
    }

    /// The week most recently chosen through `set_week` or `begin_refresh`.
    pub fn week(&self, profile: ProfileId) -> Result<Option<CalendarWeek>, StoreError> {
        self.profile(profile).map(|profile| profile.week)
    }

    /// The full current list of the profile in discovery order.
    pub fn calendars(&self, profile: ProfileId) -> Result<Vec<CalendarInfo>, StoreError> {
        let profile = self.profile(profile)?;
        if !profile.authorized {
            return Err(StoreError::Unauthorized);
        }
        Ok(profile.collections.iter().map(calendar_info).collect())
    }

    /// The same collection list even while access is hidden by a 401.
    ///
    /// A 401 hides the account and deletes its snapshots, but the view must
    /// keep the per-collection statuses and the last success time. This list
    /// does not require authorization and never exposes snapshot data:
    /// `snapshot` still returns `None` for the account and no ticket can be
    /// issued until the next login.
    pub fn calendars_for_view(&self, profile: ProfileId) -> Result<Vec<CalendarInfo>, StoreError> {
        let profile = self.profile(profile)?;
        Ok(profile.collections.iter().map(calendar_info).collect())
    }

    /// Subscribe or unsubscribe a collection. Changing the value starts a new
    /// generation and invalidates every outstanding refresh ticket. Removal
    /// also drops this collection's cached snapshot and error.
    pub fn set_selected(
        &mut self,
        profile: ProfileId,
        href: &Url,
        selected: bool,
    ) -> Result<(), StoreError> {
        let profile = self.profile_mut(profile)?;
        if !profile.authorized {
            return Err(StoreError::Unauthorized);
        }
        let changed = {
            let collection = profile
                .collections
                .iter_mut()
                .find(|c| &c.href == href)
                .ok_or(StoreError::UnknownCollection)?;
            if collection.selected != selected {
                collection.selected = selected;
                if !selected {
                    collection.snapshot = None;
                    collection.last_error = None;
                    collection.forbidden = false;
                }
                true
            } else {
                false
            }
        };
        if changed {
            invalidate(profile);
        }
        Ok(())
    }

    /// Change the display preference only. Visibility is not selection: this
    /// does not alter fetching, the snapshot, errors or the request generation.
    pub fn set_visible(
        &mut self,
        profile: ProfileId,
        href: &Url,
        visible: bool,
    ) -> Result<(), StoreError> {
        let profile = self.profile_mut(profile)?;
        if !profile.authorized {
            return Err(StoreError::Unauthorized);
        }
        let collection = profile
            .collections
            .iter_mut()
            .find(|c| &c.href == href)
            .ok_or(StoreError::UnknownCollection)?;
        collection.visible = visible;
        Ok(())
    }

    /// Invalidate every outstanding request of a profile without changing
    /// the login, week, selection, visibility, authorization or snapshots.
    ///
    /// Used when a binding outside the store changes while the local week
    /// stays equal (for example the verified time-zone identifier changes with
    /// the same offset). Every ticket issued before the call is stale and its
    /// answer is refused with `StoreError::StaleTicket`.
    pub fn invalidate_requests(&mut self, profile: ProfileId) -> Result<(), StoreError> {
        let profile = self.profile_mut(profile)?;
        invalidate(profile);
        Ok(())
    }

    /// Start the one current refresh request for a collection and week.
    ///
    /// The returned ticket is opaque and one-shot. A newer request for the
    /// same collection supersedes the previous one. Choosing another week is
    /// applied first through `set_week`, so it invalidates the outstanding
    /// tickets of every collection of the profile even when this call is then
    /// refused by the Retry-After window. Selection/login/logout changes also
    /// invalidate through the access generation.
    pub fn begin_refresh(
        &mut self,
        profile: ProfileId,
        href: &Url,
        week: &CalendarWeek,
        now: SystemTime,
    ) -> Result<RefreshTicket, StoreError> {
        // The week change is local and must win before the retry gate check.
        self.set_week(profile, week)?;
        let serial = self.next_ticket;
        let profile = self.profile_mut(profile)?;
        let profile_id = profile.id;
        if !profile.authorized {
            return Err(StoreError::Unauthorized);
        }
        clear_expired_retry(profile, now);
        if let Some(until) = profile.retry_until {
            return Err(StoreError::RateLimited {
                status: profile.retry_status.unwrap_or(429),
                retry_after: Some(RetryAfter::DateTime(until)),
            });
        }
        let principal = profile
            .principal
            .clone()
            .ok_or(StoreError::UnknownCollection)?;
        let collection = profile
            .collections
            .iter_mut()
            .find(|c| &c.href == href)
            .ok_or(StoreError::UnknownCollection)?;
        if !collection.selected {
            return Err(StoreError::NotSelected);
        }
        collection.active = Some(serial);
        let generation = profile.generation;
        self.next_ticket = serial.wrapping_add(1);
        Ok(RefreshTicket {
            store_id: self.store_id,
            key: SnapshotKey {
                provider: Provider::Yandex,
                profile: profile_id,
                principal,
                href: href.clone(),
                week: *week,
            },
            generation,
            serial,
        })
    }

    /// Apply the outcome of the currently valid ticket.
    ///
    /// A stale ticket returns `StoreError::StaleTicket` and changes nothing:
    /// neither a snapshot nor a recorded error. An accepted success replaces
    /// the snapshot only when its `week` equals the ticket's week (empty
    /// events are a complete empty answer and clear the old events). An
    /// accepted error keeps the previous snapshot except for 401 (hides the
    /// account and deletes all profile snapshots) and 403 (hides the
    /// collection and deletes only its snapshot). A 429/503 with Retry-After
    /// extends the account-wide `begin_refresh` gate to the maximum deadline.
    pub fn complete(
        &mut self,
        ticket: RefreshTicket,
        outcome: Result<CalendarQueryResult, CalendarError>,
        now: SystemTime,
    ) -> Result<RefreshCompletion, StoreError> {
        if ticket.store_id != self.store_id {
            return Err(StoreError::StaleTicket);
        }
        let profile = self
            .profiles
            .iter_mut()
            .find(|p| p.id == ticket.key.profile)
            .ok_or(StoreError::StaleTicket)?;
        if profile.generation != ticket.generation
            || profile.principal.as_ref() != Some(&ticket.key.principal)
        {
            return Err(StoreError::StaleTicket);
        }
        let collection = profile
            .collections
            .iter_mut()
            .find(|c| c.href == ticket.key.href)
            .ok_or(StoreError::StaleTicket)?;
        if collection.active != Some(ticket.serial) || !collection.selected {
            return Err(StoreError::StaleTicket);
        }
        collection.active = None;

        match outcome {
            Ok(result) => {
                if result.week != ticket.key.week {
                    return Err(StoreError::WeekMismatch);
                }
                let events = result.events.len();
                collection.snapshot = Some(StoredSnapshot {
                    key: ticket.key,
                    events: result.events,
                    fetched_at: now,
                });
                collection.last_error = None;
                collection.forbidden = false;
                Ok(RefreshCompletion::Stored { events })
            }
            Err(error) => {
                collection.last_error = Some(error.clone());
                if matches!(error, CalendarError::Forbidden) {
                    collection.forbidden = true;
                    // A definite denial must not be revealed again by a later
                    // login: only this collection's old data is removed.
                    collection.snapshot = None;
                }
                if matches!(error, CalendarError::Unauthorized) {
                    profile.authorized = false;
                    profile.retry_until = None;
                    profile.retry_status = None;
                    // A 401 is a definite loss of account access: re-login
                    // must not bring back any previously stored event data.
                    for other in &mut profile.collections {
                        other.snapshot = None;
                    }
                    invalidate(profile);
                } else if let CalendarError::RateLimited { status, retry_after } = &error {
                    extend_retry(profile, *status, *retry_after, now);
                }
                Ok(RefreshCompletion::Failed { error })
            }
        }
    }

    /// The last snapshot for the collection, but only when the requested week
    /// matches its complete key and access is not hidden by 401/403.
    ///
    /// Visibility is not checked: it is a display preference, not a selection
    /// or access decision.
    pub fn snapshot<'a>(
        &'a self,
        profile: ProfileId,
        href: &Url,
        week: &CalendarWeek,
    ) -> Option<&'a StoredSnapshot> {
        let state = self.profiles.iter().find(|p| p.id == profile)?;
        if !state.authorized {
            return None;
        }
        let collection = state.collections.iter().find(|c| &c.href == href)?;
        if !collection.selected || collection.forbidden {
            return None;
        }
        let snapshot = collection.snapshot.as_ref()?;
        let expected = SnapshotKey {
            provider: Provider::Yandex,
            profile,
            principal: state.principal.clone()?,
            href: href.clone(),
            week: *week,
        };
        (snapshot.key == expected).then_some(snapshot)
    }

    /// The absolute end of the account's Retry-After window, while known.
    pub fn retry_until(&self, profile: ProfileId) -> Option<SystemTime> {
        self.profiles
            .iter()
            .find(|p| p.id == profile)
            .and_then(|p| p.retry_until)
    }

    fn profile(&self, profile: ProfileId) -> Result<&ProfileState, StoreError> {
        self.profiles
            .iter()
            .find(|p| p.id == profile)
            .ok_or(StoreError::UnknownProfile)
    }

    fn profile_mut(&mut self, profile: ProfileId) -> Result<&mut ProfileState, StoreError> {
        self.profiles
            .iter_mut()
            .find(|p| p.id == profile)
            .ok_or(StoreError::UnknownProfile)
    }
}

/// Add a Retry-After hint to `now`, clamping an absurd value to the largest
/// representable deadline instead of overflowing into an immediate retry.
fn retry_deadline(now: SystemTime, hint: RetryAfter) -> SystemTime {
    let wait = hint.wait_from(now);
    if let Some(deadline) = now.checked_add(wait) {
        return deadline;
    }
    let mut seconds = wait.as_secs();
    loop {
        seconds /= 2;
        if let Some(deadline) = now.checked_add(Duration::from_secs(seconds)) {
            return deadline;
        }
    }
}

/// Start a new access generation and invalidate every outstanding ticket.
fn invalidate(profile: &mut ProfileState) {
    profile.generation = profile.generation.wrapping_add(1);
    profile.active_discovery = None;
    for collection in &mut profile.collections {
        collection.active = None;
    }
}

/// Drop a Retry-After gate whose deadline has already arrived.
fn clear_expired_retry(profile: &mut ProfileState, now: SystemTime) {
    if let Some(until) = profile.retry_until {
        if now >= until {
            profile.retry_until = None;
            profile.retry_status = None;
        }
    }
}

/// Extend the account-wide Retry-After gate, never shorten or clear it.
///
/// A late 429/503 without a hint, or with a deadline earlier than the current
/// one, leaves the existing gate and its status intact. Only a strictly later
/// deadline replaces them. Used by refresh and discovery completions alike.
fn extend_retry(
    profile: &mut ProfileState,
    status: u16,
    hint: Option<RetryAfter>,
    now: SystemTime,
) {
    clear_expired_retry(profile, now);
    let Some(hint) = hint else {
        return;
    };
    let deadline = retry_deadline(now, hint);
    let extends = profile
        .retry_until
        .map_or(true, |existing| deadline > existing);
    if extends {
        profile.retry_until = Some(deadline);
        profile.retry_status = Some(status);
    }
}

/// Apply the account-wide part of an accepted failure.
fn apply_profile_failure(profile: &mut ProfileState, error: &CalendarError, now: SystemTime) {
    match error {
        CalendarError::Unauthorized => {
            profile.authorized = false;
            profile.retry_until = None;
            profile.retry_status = None;
            for collection in &mut profile.collections {
                collection.snapshot = None;
            }
            invalidate(profile);
        }
        CalendarError::RateLimited { status, retry_after } => {
            extend_retry(profile, *status, *retry_after, now);
        }
        _ => {}
    }
}

/// One view-safe collection summary; never includes event data.
fn calendar_info(collection: &CollectionState) -> CalendarInfo {
    CalendarInfo {
        href: collection.href.clone(),
        display_name: collection.display_name.clone(),
        selected: collection.selected,
        visible: collection.visible,
        forbidden: collection.forbidden,
        has_snapshot: collection.snapshot.is_some(),
        last_error: collection.last_error.clone(),
    }
}

/// Validate every URL in a discovery answer before any of it is installed.
fn validate_discovery(discovery: &YandexDiscovery) -> Result<(), UrlRejection> {
    validate_yandex_url(&discovery.principal)?;
    validate_yandex_url(&discovery.home_set)?;
    for calendar in &discovery.calendars {
        validate_yandex_url(&calendar.href)?;
    }
    Ok(())
}

/// Replace the full list from an already validated discovery answer.
fn apply_discovery(profile: &mut ProfileState, discovery: &YandexDiscovery) -> usize {
    let principal_changed = profile
        .principal
        .as_ref()
        .is_some_and(|old| old != &discovery.principal);
    profile.principal = Some(discovery.principal.clone());
    if principal_changed {
        invalidate(profile);
        // A different principal is a different owner. Nothing attached to the
        // old collection hrefs (subscription, visibility, denial, error or
        // snapshot) may follow the href to the new owner.
        profile.collections.clear();
    }

    let mut old = std::mem::take(&mut profile.collections);
    let mut next = Vec::with_capacity(discovery.calendars.len());
    let mut seen = HashSet::new();
    for incoming in &discovery.calendars {
        if !seen.insert(incoming.href.as_str().to_owned()) {
            continue;
        }
        if let Some(index) = old.iter().position(|c| c.href == incoming.href) {
            let mut state = old.swap_remove(index);
            state.display_name = incoming.display_name.clone();
            next.push(state);
        } else {
            next.push(CollectionState {
                href: incoming.href.clone(),
                display_name: incoming.display_name.clone(),
                selected: false,
                visible: true,
                forbidden: false,
                snapshot: None,
                last_error: None,
                active: None,
            });
        }
    }
    profile.collections = next;
    profile.collections.len()
}
