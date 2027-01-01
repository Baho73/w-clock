//! Coordinator: the single non-UI owner of the calendar state.
//!
//! T-004 / T-005. One `CalendarCoordinator` owns the `CalendarVault` (and
//! through it the single store and the Google branch), a bounded event mailbox
//! for commands and network results, independent network executors (one
//! blocking request at a time per account) and the immutable last view for the
//! window and the account dialog. No UI code touches the vault, the store or a
//! ticket. Google refresh/calendarList/events travel through the injected
//! `GoogleSync` adapter; no client file, socket or browser is opened here.
//!
//! Key rules implemented here:
//! * the vault's durable `unfinished` mark is written by `begin_*` before any
//!   network call; when that write fails no ticket is issued and no worker is
//!   started;
//! * exactly one operation per profile: the coordinator never begins a new
//!   request (discovery or collection refresh) while one is in flight for the
//!   same profile; accounts are independent of each other;
//! * a worker returns the original opaque ticket with its outcome and the
//!   coordinator applies it through `CalendarVault::complete` — a stale ticket
//!   changes nothing, and a failed write never publishes a new success;
//! * a new week or a new verified zone version (even one with the same UTC
//!   offset), a login, a selection change, a 401 and a disconnect all
//!   invalidate old answers;
//! * pause stops automatic requests (manual refresh is still allowed), 401
//!   stops retries until the next login, and 429/503 use an account-wide
//!   exponential backoff 1, 2, 4, 8, 16, 32, 60, 60 minutes, never earlier
//!   than the server's Retry-After, reset after a fully successful cycle;
//! * Google accounts: one operation at a time, one shared token refresh per
//!   account per cycle after a 401 with one retry, a durable RotationPending
//!   marker before the refresh, confirmed temporary refusal keeps the old
//!   token, a lost result blocks it until sign-in, 403 AccessLost/404 hides
//!   that calendar's snapshot, and 403 quota / 429 / 5xx use the same
//!   account-wide exponential backoff with Google Retry-After;
//! * wake() and a week/zone change invalidate every outstanding answer
//!   (including an in-flight token refresh), disconnect and a same-sub login
//!   bump the account's ephemeral session generation;
//! * shutdown stops the owner loop without waiting for a network call.
//!
//! The view never carries credentials, a client, tickets or ports. All its
//! `Debug` implementations are redacted; only counts, flags, times and safe
//! typed errors are shown.

// START_MODULE_CONTRACT
//   PURPOSE: Single non-UI owner of the calendar vault and store: commands, network executors, account-wide retry rules and the immutable last view for the window and the account dialog, for Yandex and Google accounts.
//   SCOPE: CalendarCoordinator handle (bounded mailbox, at most one operation per profile/Google account, independent accounts), ticket-bound worker results applied through CalendarVault, pause/manual refresh, 401/403 handling, zone/week/wake invalidation, 429/503 backoff 1..60 minutes with Retry-After, Google shared refresh + one retry, durable rotation marker, temporary-vs-lost classification, immutable CalendarView with per-collection status/attempt/success/error/next attempt and Google sync state, shutdown without waiting for the network. No UI, no credentials or client in the view, no schedule storage.
//   DEPENDS: M-CALENDAR, M-CALENDAR-SYNC zone/vault
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarCoordinator - handle: non-blocking commands, view(), version(), tick(), shutdown()/join_owner().
//   CalendarClock / SystemCalendarClock / CoordinatorConfig - injected time source and optional view-version notification.
//   CalendarView / ProfileView / CollectionView / SnapshotView - immutable last view; no credentials, clients or tickets.
//   GoogleAccountView / GoogleCalendarView / GoogleDatedInstance / GoogleInstanceTime - Google branch for T-006/T-007 (verified sub + session generation, calendarId, label, selection/visibility, Option week + event.id instances) plus T-005 sync state: auth_state, pause/interval, last full success, copy age, per-calendar status/error/attempt/success.
//   GoogleSync - injected Google network seam (login, reauthorize, refresh, list_calendars, list_events); list calls take bound tokens and must verify the client binding before the network; crate::google::GoogleAdapter is the real OAuth/reader implementation.
//   GoogleLoginView / GoogleLoginHandle / GoogleLoginStartError / google_login / google_reauth / google_cancel_login / google_login_view - one interactive sign-in: google_login/google_reauth return a handle synchronously (unique attempt id + shared cancel flag; cancel works before the owner accepts and with a full mailbox); the flag is checked before the worker starts and before a result is applied; before the vault write the owner atomically moves active→committing under the same mutex (cancel then returns false, another login is Busy; finish only its own live attempt, Cancelled is never overwritten); the mutex is not held during I/O; worker login/reauthorize with expected sub only (no old refresh-token fallback).
//   GoogleAccountError - content-free account-level Google problem (calendar list, temporary refresh, reauth, lost refresh result).
//   CollectionStatus / StorageFailure / ViewNotice / CommandRejected - safe status and failure categories.
//   backoff_minutes / rate_limit_deadline / google_rate_limit_deadline / google_rate_limit_hint - pure account-wide 429/503 delay and Retry-After rule.
//   google_disconnect / google_retry_disconnect / google_set_paused / google_set_interval_minutes / google_refresh_now / google_retry_now / google_sign_out take CalendarSession; google_set_selected / google_set_visible / google_set_style take CalendarCollectionTarget; a stale generation is refused. google_connect is a cfg(test) seam only. wake() invalidates all in-flight answers.
// END_MODULE_MAP

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use url::Url;
use w_clock_calendar::{
    CalendarError, CalendarEvent, CalendarQueryResult, Credentials,
    DiscoveryCompletion, DiscoveryTicket, ProfileId, RefreshCompletion, RefreshTicket, RetryAfter,
    StoreError, TransportError, YandexDav, YandexDiscovery,
};

use super::appearance::{
    AppearanceReceipt, AppearanceUpdate, CalendarAppearance, CalendarStyle, CalendarStyleView,
};
use super::google_store::{
    GoogleAuthState, GoogleCalendarCompletion, GoogleCalendarRefreshTicket,
    GoogleTokenRefreshOutcome, GoogleTokenRefreshTicket,
};
use super::identity::{
    CalendarAccountKey, CalendarCollectionKey, CalendarCollectionTarget, CalendarSession,
    GoogleAccountKey, GoogleCalendarId, GoogleCalendarKey, GoogleEventId, GoogleSub,
    SessionGeneration, YandexCollectionKey,
};
use super::vault::{CalendarVault, ProfileKey, VaultError};
use crate::google::{
    GoogleBoundTokens, GoogleCalendar as GoogleCalendarEntry, GoogleCalendarError, GoogleHttpError,
    GoogleLoginCancel, GoogleLoginError, GoogleRetryAfter,
};
use super::zone::CalendarZone;

/// Capacity of the one bounded mailbox shared by UI commands and worker
/// results. The UI never blocks on it: `try_send` is used and a full mailbox
/// is reported as `CommandRejected::Full`.
pub const EVENT_QUEUE_CAPACITY: usize = 256;

/// A wall clock seam. The coordinator reads time only through this trait, so
/// tests drive the whole scheduling and retry logic with a manual clock.
pub trait CalendarClock: Send + Sync {
    fn now(&self) -> SystemTime;
}

/// The production clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCalendarClock;

impl CalendarClock for SystemCalendarClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Called with the new view version after every published view. T-007 wires
/// this to a pointer-free `PostMessage`; the number is the whole payload.
pub type ViewNotify = Arc<dyn Fn(u64) + Send + Sync>;

/// Replaceable Google network seam used by the coordinator. The production
/// implementation (`crate::google::GoogleAdapter`) wraps the real OAuth client
/// and the Calendar API v3 reader; tests substitute a scripted fake. Nothing is
/// called before a coordinator command or a due scheduled refresh.
pub trait GoogleSync: Send + Sync {
    /// Interactive first login (the browser may open only inside this call).
    fn login(&self, cancel: &GoogleLoginCancel) -> Result<GoogleBoundTokens, GoogleLoginError>;
    /// Interactive re-login of the existing verified sub. `previous` is the
    /// still-bound token set from the vault, if there is one.
    fn reauthorize(
        &self,
        expected_sub: &GoogleSub,
        previous: Option<&GoogleBoundTokens>,
        cancel: &GoogleLoginCancel,
    ) -> Result<GoogleBoundTokens, GoogleLoginError>;
    /// Exchange the refresh token of the bound account for new tokens.
    fn refresh(&self, previous: &GoogleBoundTokens) -> Result<GoogleBoundTokens, GoogleLoginError>;
    /// Read every page of the calendar list. The adapter must verify the
    /// client binding of these tokens before any network request.
    fn list_calendars(
        &self,
        tokens: &GoogleBoundTokens,
    ) -> Result<Vec<GoogleCalendarEntry>, GoogleCalendarError>;
    /// Read every page of the expanded week events of one calendar. The
    /// adapter must verify the client binding before any network request.
    fn list_events(
        &self,
        tokens: &GoogleBoundTokens,
        calendar_id: &GoogleCalendarId,
        week: w_clock_calendar::CalendarWeek,
    ) -> Result<Vec<GoogleDatedInstance>, GoogleCalendarError>;
}

/// Construction options of a coordinator.
pub struct CoordinatorConfig {
    /// Time source; `SystemCalendarClock` by default.
    pub clock: Arc<dyn CalendarClock>,
    /// Optional notification about a newly published view version.
    pub notify: Option<ViewNotify>,
    /// Google refresh/calendar seam. `None` disables Google networking: the
    /// restored Google copies and settings are still published, but no request
    /// is ever attempted.
    pub google: Option<Arc<dyn GoogleSync>>,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemCalendarClock),
            notify: None,
            google: None,
        }
    }
}

/// Why a command could not be put into the coordinator mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandRejected {
    /// The coordinator was shut down.
    Stopped,
    /// The bounded mailbox is full; retry on the next timer tick.
    Full,
}

impl fmt::Display for CommandRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => f.write_str("координатор календарей остановлен"),
            Self::Full => f.write_str("очередь команд календарей переполнена"),
        }
    }
}

impl std::error::Error for CommandRejected {}

/// A local failure category shown instead of a payload. Details of a failed
/// disk operation are never put into the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageFailure {
    /// The unfinished mark could not be written before a request: no request was sent.
    Begin,
    /// An outcome could not be written: it was not accepted as saved.
    Save,
}

/// The latest locally raised command-level problem (for example an invalid
/// interval or a pending deletion). The text is the safe `Display` of the
/// error, never credentials or calendar content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewNotice {
    pub at: SystemTime,
    pub text: String,
}

/// Per-collection status shown in the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectionStatus {
    /// Not subscribed: no refresh is scheduled for this collection.
    NotSelected,
    /// Subscribed and waiting for its scheduled refresh.
    Waiting,
    /// A refresh request for this collection is in flight.
    InFlight,
    /// The current week has a complete snapshot and the last attempt did not fail.
    Ready,
    /// The last attempt failed; an older snapshot may remain visible.
    Failed,
    /// The collection answered 403 and is hidden until a successful refresh.
    Forbidden,
    /// The account is hidden after a 401 until the next login.
    Unauthorized,
    /// The account is paused: no automatic refresh is scheduled.
    Paused,
}

/// The last complete snapshot for the current week of one collection.
#[derive(Clone)]
pub struct SnapshotView {
    pub fetched_at: SystemTime,
    pub events: Arc<[CalendarEvent]>,
}

impl fmt::Debug for SnapshotView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotView")
            .field("events", &self.events.len())
            .field("fetched_at", &self.fetched_at)
            .finish()
    }
}

/// One calendar collection of the immutable view.
#[derive(Clone)]
pub struct CollectionView {
    /// Collection identity. `Debug` never prints it.
    pub href: Url,
    pub display_name: Option<String>,
    pub selected: bool,
    pub visible: bool,
    /// The collection was refused with 403 and its old data was deleted.
    pub forbidden: bool,
    pub status: CollectionStatus,
    pub last_attempt_at: Option<SystemTime>,
    pub last_success_at: Option<SystemTime>,
    /// Age of `last_success_at` at `CalendarView::sampled_at`.
    pub last_success_age: Option<Duration>,
    /// Last accepted error of this collection (temporary failures keep the snapshot).
    pub error: Option<CalendarError>,
    /// When this collection is next due for an automatic or manual attempt.
    pub next_attempt_at: Option<SystemTime>,
    /// The complete snapshot for the current verified week, if any.
    pub snapshot: Option<SnapshotView>,
}

impl fmt::Debug for CollectionView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectionView")
            .field("href", &"<redacted>")
            .field("display_name", &self.display_name.as_ref().map(|_| "<redacted>"))
            .field("selected", &self.selected)
            .field("visible", &self.visible)
            .field("forbidden", &self.forbidden)
            .field("status", &self.status)
            .field("last_attempt_at", &self.last_attempt_at)
            .field("last_success_at", &self.last_success_at)
            .field("last_success_age", &self.last_success_age)
            .field("error", &self.error)
            .field("next_attempt_at", &self.next_attempt_at)
            .field("snapshot", &self.snapshot)
            .finish()
    }
}

/// One account in the immutable view. For a pending deletion `profile` is
/// `None` (the account is already hidden) and `deleting` is true.
#[derive(Clone)]
pub struct ProfileView {
    /// Stable provider + normalized login key (Debug redacted).
    pub key: ProfileKey,
    pub profile: Option<ProfileId>,
    /// Discovered principal URL of this profile, if known. It is part of the
    /// appearance binding: a different principal is a different owner.
    pub principal: Option<Url>,
    pub paused: bool,
    pub interval_minutes: u32,
    pub deleting: bool,
    pub authorized: bool,
    /// After an interrupted network cycle the account is re-checking every collection.
    pub recovering: bool,
    /// A request of this account is in flight.
    pub in_flight: bool,
    /// Next automatic refresh cycle, if one is scheduled.
    pub next_refresh_at: Option<SystemTime>,
    /// End of the account-wide Retry-After/backoff gate, while it is in the future.
    pub retry_after_until: Option<SystemTime>,
    pub last_attempt_at: Option<SystemTime>,
    /// Last account-level error (a discovery error or a 401 that hid the account).
    pub last_error: Option<CalendarError>,
    /// A local storage write failed; the corresponding change was not saved.
    pub storage_error: Option<StorageFailure>,
    pub collections: Vec<CollectionView>,
}

impl ProfileView {
    /// The account address as normalized by the vault (for display).
    pub fn login(&self) -> &str {
        self.key.login()
    }

    pub fn selected_count(&self) -> usize {
        self.collections.iter().filter(|c| c.selected).count()
    }

    pub fn collection(&self, href: &Url) -> Option<&CollectionView> {
        self.collections.iter().find(|c| &c.href == href)
    }
}

impl fmt::Debug for ProfileView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileView")
            .field("key", &self.key)
            .field("profile", &self.profile)
            .field("principal", &self.principal.as_ref().map(|_| "<redacted>"))
            .field("paused", &self.paused)
            .field("interval_minutes", &self.interval_minutes)
            .field("deleting", &self.deleting)
            .field("authorized", &self.authorized)
            .field("recovering", &self.recovering)
            .field("in_flight", &self.in_flight)
            .field("next_refresh_at", &self.next_refresh_at)
            .field("retry_after_until", &self.retry_after_until)
            .field("last_attempt_at", &self.last_attempt_at)
            .field("last_error", &self.last_error)
            .field("storage_error", &self.storage_error)
            .field("collections", &self.collections.len())
            .finish()
    }
}

/// The temporal form of one expanded Google event instance in the synthetic
/// view (T-001 contract for T-006).
#[derive(Clone, PartialEq, Eq)]
pub enum GoogleInstanceTime {
    /// A timed instance: the real half-open UTC interval [start, end).
    Utc {
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
    },
    /// An all-day instance: local calendar dates [start_date, end_date); the
    /// end date is exclusive, as in Google's own DATE fields.
    LocalDate {
        start_date: chrono::NaiveDate,
        end_date: chrono::NaiveDate,
    },
}

impl fmt::Debug for GoogleInstanceTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Utc { .. } => f.debug_struct("GoogleInstanceTime::Utc").finish_non_exhaustive(),
            Self::LocalDate { .. } => f
                .debug_struct("GoogleInstanceTime::LocalDate")
                .finish_non_exhaustive(),
        }
    }
}

/// One expanded Google event instance: the Google event `id` (never the
/// iCalUID), its labels and either the UTC interval or the local all-day
/// dates. `Debug` never prints the title, location, id or dates.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleDatedInstance {
    pub event_id: GoogleEventId,
    pub title: String,
    pub location: Option<String>,
    pub time: GoogleInstanceTime,
    pub transparent: bool,
    pub tentative: bool,
}

impl fmt::Debug for GoogleDatedInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleDatedInstance")
            .field("event_id", &self.event_id)
            .field("title", &"<redacted>")
            .field("location", &self.location.as_ref().map(|_| "<redacted>"))
            .field("time", &self.time)
            .field("transparent", &self.transparent)
            .field("tentative", &self.tentative)
            .finish()
    }
}

/// One Google calendar ring of the CalendarView: the calendar key part and
/// display name, selection/visibility, the week binding and the dated
/// instances plus the T-005 sync status. Its style is the shared
/// `CalendarView::styles` entry under
/// `CalendarCollectionKey::Google(account, calendar_id)`.
#[derive(Clone)]
pub struct GoogleCalendarView {
    pub calendar_id: GoogleCalendarId,
    pub display_name: Option<String>,
    /// True for the account's Google "primary" calendar. Used only for the
    /// dialog's human label; never shows the opaque calendar id or sub.
    pub primary: bool,
    pub selected: bool,
    pub visible: bool,
    /// The verified week these instances are the complete result for, or
    /// `None` when there is no complete snapshot for the current week. T-006
    /// projects this calendar only when it is `Some` and equals the verified
    /// `CalendarView::zone` week.
    pub week: Option<w_clock_calendar::CalendarWeek>,
    pub instances: Arc<[GoogleDatedInstance]>,
    /// Sync status of this calendar, in the same vocabulary as a Yandex
    /// collection.
    pub status: CollectionStatus,
    pub last_attempt_at: Option<SystemTime>,
    /// Fetch time of the current-week snapshot shown in `instances`.
    pub last_success_at: Option<SystemTime>,
    /// Age of `last_success_at` at `CalendarView::sampled_at`.
    pub last_success_age: Option<Duration>,
    /// Last accepted failure of this calendar; an older copy may remain.
    pub error: Option<GoogleCalendarError>,
    /// When this calendar is next due for an automatic attempt.
    pub next_attempt_at: Option<SystemTime>,
}

impl GoogleCalendarView {
    /// The provider-typed stable key used by styles and drafts.
    pub fn collection_key(&self, account: &GoogleAccountKey) -> CalendarCollectionKey {
        CalendarCollectionKey::Google(GoogleCalendarKey::new(
            account.clone(),
            self.calendar_id.clone(),
        ))
    }
}

impl fmt::Debug for GoogleCalendarView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleCalendarView")
            .field("calendar_id", &self.calendar_id)
            .field("display_name", &self.display_name.as_ref().map(|_| "<redacted>"))
            .field("primary", &self.primary)
            .field("selected", &self.selected)
            .field("visible", &self.visible)
            .field("week", &self.week.as_ref().map(|_| "<redacted>"))
            .field("instances", &self.instances.len())
            .field("status", &self.status)
            .field("last_attempt_at", &self.last_attempt_at)
            .field("last_success_at", &self.last_success_at)
            .field("last_success_age", &self.last_success_age)
            .field("error", &self.error)
            .field("next_attempt_at", &self.next_attempt_at)
            .finish()
    }
}

/// Account-level Google sync problem shown in the view. No credentials, ids
/// or payloads; only the typed, content-free category.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleAccountError {
    /// The calendarList read failed (not a 401, quota or server delay).
    Calendar(GoogleCalendarError),
    /// A proven temporary token-endpoint refusal without rotation: the old
    /// token stays active and a later cycle retries.
    RefreshTemporary,
    /// invalid_grant / rejected client: a new sign-in is required.
    ReauthRequired,
    /// The refresh answer was lost or could not be saved: the previous token
    /// is blocked and a new sign-in is required.
    RefreshResultLost,
}

/// Secret-free state and receipt of the single interactive Google sign-in.
/// It is not part of the immutable CalendarView: read it with
/// `CalendarCoordinator::google_login_view()` after a view notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoogleLoginView {
    /// Id of the current or last attempt (0 = no attempt yet).
    pub attempt: u64,
    /// True while the login/reauthorize worker is running.
    pub in_progress: bool,
    /// Verified-sub target of a reauthorization; None for a new sign-in.
    pub account: Option<GoogleAccountKey>,
    /// Result of the last finished attempt: the stable account key on success
    /// or a content-free failure. `Cancelled` is also the receipt of an
    /// attempt invalidated by epoch/wake/logout/disconnect/exit.
    pub outcome: Option<Result<GoogleAccountKey, GoogleLoginError>>,
}

impl Default for GoogleLoginView {
    fn default() -> Self {
        Self {
            attempt: 0,
            in_progress: false,
            account: None,
            outcome: None,
        }
    }
}

/// Why a new interactive Google sign-in could not be started synchronously.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleLoginStartError {
    /// Another sign-in attempt is already starting or running.
    Busy,
    /// The CalendarSession generation is no longer the current one.
    StaleSession,
    /// The bounded mailbox is full; nothing was started.
    Full,
    /// The coordinator was shut down.
    Stopped,
}

impl fmt::Display for GoogleLoginStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("вход Google уже выполняется"),
            Self::StaleSession => f.write_str("сеанс Google устарел"),
            Self::Full => f.write_str("очередь команд календарей переполнена"),
            Self::Stopped => f.write_str("координатор календарей остановлен"),
        }
    }
}

impl std::error::Error for GoogleLoginStartError {}

/// Handle of one interactive Google sign-in attempt, returned synchronously by
/// `google_login` / `google_reauth`: a unique attempt id plus the shared cancel
/// flag. `cancel()` sets the flag directly — before the owner accepts the start
/// command and even while the mailbox is full.
#[derive(Clone)]
pub struct GoogleLoginHandle {
    attempt: u64,
    cancel: GoogleLoginCancel,
    control: Arc<GoogleLoginControl>,
}

impl GoogleLoginHandle {
    /// Unique id of this attempt (what `google_login_view().attempt` reports).
    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    /// Cancel this attempt synchronously (idempotent). A late worker answer is
    /// ignored; a never-accepted start command spawns no worker.
    pub fn cancel(&self) {
        self.control.cancel_attempt(self.attempt);
    }

    /// A clone of the shared cancel flag (any clone cancels the same attempt).
    pub fn cancel_token(&self) -> GoogleLoginCancel {
        self.cancel.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl fmt::Debug for GoogleLoginHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleLoginHandle")
            .field("attempt", &self.attempt)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

/// Shared state of the single interactive Google sign-in: the receipt view,
/// the active reservation and the attempt counter. The window thread allocates
/// and cancels attempts here synchronously, without waiting for the owner.
struct GoogleLoginState {
    view: GoogleLoginView,
    active: Option<GoogleLoginActive>,
    next_attempt: u64,
}

#[derive(Clone)]
struct GoogleLoginActive {
    attempt: u64,
    cancel: GoogleLoginCancel,
    target: Option<GoogleAccountKey>,
    /// The owner has accepted the start command (and may have spawned a
    /// worker). An event queued before the start must not cancel this attempt.
    accepted: bool,
    /// The owner took the atomic active -> committing transition and is now
    /// writing the verified tokens to the vault (the mutex is NOT held during
    /// that disk I/O). While committing, cancel() is refused and a new login
    /// is Busy.
    committing: bool,
}

struct GoogleLoginControl {
    state: Mutex<GoogleLoginState>,
    sender: SyncSender<Event>,
}

impl GoogleLoginControl {
    fn new(sender: SyncSender<Event>) -> Self {
        Self {
            state: Mutex::new(GoogleLoginState {
                view: GoogleLoginView::default(),
                active: None,
                next_attempt: 0,
            }),
            sender,
        }
    }

    fn view(&self) -> GoogleLoginView {
        self.state.lock().unwrap().view.clone()
    }

    fn active(&self, attempt: u64) -> Option<GoogleLoginActive> {
        self.state
            .lock()
            .unwrap()
            .active
            .as_ref()
            .filter(|active| active.attempt == attempt)
            .cloned()
    }

    /// The owner accepted the start command: later epoch/disconnect/sign-out
    /// events may cancel this attempt; earlier queued events could not.
    fn mark_accepted(&self, attempt: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        match state.active.as_mut() {
            Some(active) if active.attempt == attempt => {
                active.accepted = true;
                true
            }
            _ => false,
        }
    }

    /// Atomically move a live, accepted, not-yet-cancelled attempt to the
    /// `committing` phase under the same mutex as cancel_attempt/begin. After
    /// this returns true the caller does the vault write without the lock:
    /// cancel_attempt now returns false and begin (another login) is Busy
    /// until finish() releases the attempt.
    fn begin_commit(&self, attempt: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(active) = state.active.as_mut() else {
            return false;
        };
        if active.attempt != attempt
            || !active.accepted
            || active.committing
            || active.cancel.is_cancelled()
        {
            return false;
        }
        active.committing = true;
        true
    }

    /// Reserve the one sign-in attempt synchronously. `Busy` means another
    /// attempt is starting or running and its state is left untouched.
    fn begin(
        &self,
        target: Option<GoogleAccountKey>,
    ) -> Result<(u64, GoogleLoginCancel), GoogleLoginStartError> {
        let mut state = self.state.lock().unwrap();
        if state.active.is_some() {
            return Err(GoogleLoginStartError::Busy);
        }
        let attempt = state.next_attempt.wrapping_add(1).max(1);
        state.next_attempt = attempt;
        let cancel = GoogleLoginCancel::new();
        state.active = Some(GoogleLoginActive {
            attempt,
            cancel: cancel.clone(),
            target: target.clone(),
            accepted: false,
            committing: false,
        });
        state.view = GoogleLoginView {
            attempt,
            in_progress: true,
            account: target,
            outcome: None,
        };
        Ok((attempt, cancel))
    }

    /// Undo `begin` when the start command could not be put into the mailbox.
    fn abort_begin(&self, attempt: u64) {
        let mut state = self.state.lock().unwrap();
        if state
            .active
            .as_ref()
            .is_some_and(|active| active.attempt == attempt)
        {
            state.active = None;
        }
        if state.view.attempt == attempt && state.view.in_progress {
            state.view.in_progress = false;
            state.view.outcome = None;
        }
    }

    /// Synchronous cancel of one attempt: set the shared flag, clear the active
    /// reservation and record the Cancelled receipt. Never touches another
    /// attempt. The best-effort wake-up command is not required for the flag.
    fn cancel_attempt(&self, attempt: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(active) = state
            .active
            .as_ref()
            .filter(|active| active.attempt == attempt)
            .cloned()
        else {
            return false;
        };
        if active.committing {
            // The tokens are already being written: cancellation lost the
            // race, the attempt must finish and publish its own outcome.
            return false;
        }
        active.cancel.cancel();
        state.active = None;
        if state.view.attempt == attempt && state.view.in_progress {
            state.view.in_progress = false;
            state.view.outcome = Some(Err(GoogleLoginError::Cancelled));
        }
        drop(state);
        let _ = self
            .sender
            .try_send(Event::Command(Command::GoogleLoginCancel { attempt }));
        true
    }

    /// Release the reservation and publish the final receipt of `attempt`.
    /// Only this attempt's own live record is finalized: a cancelled,
    /// superseded or foreign attempt is left untouched (Cancelled stays).
    fn finish(&self, attempt: u64, outcome: Result<GoogleAccountKey, GoogleLoginError>) {
        let mut state = self.state.lock().unwrap();
        if !state
            .active
            .as_ref()
            .is_some_and(|active| active.attempt == attempt)
        {
            return;
        }
        state.active = None;
        if state.view.attempt == attempt && state.view.in_progress {
            state.view.in_progress = false;
            state.view.outcome = Some(outcome);
        }
    }
}

/// One Google account of the CalendarView: the stable verified-sub key, the
/// ephemeral session generation, its calendar rings and the account-level
/// T-005 sync state (authorization, pause, interval, full-success time,
/// errors and retry deadlines).
#[derive(Clone)]
pub struct GoogleAccountView {
    pub account: GoogleAccountKey,
    pub session: SessionGeneration,
    pub calendars: Vec<GoogleCalendarView>,
    /// Active / RotationPending (blocked after a lost refresh) / LoginRequired.
    pub auth_state: GoogleAuthState,
    pub paused: bool,
    pub interval_minutes: u32,
    pub deleting: bool,
    pub in_flight: bool,
    pub last_attempt_at: Option<SystemTime>,
    /// Time of the last fully successful cycle (all selected calendars).
    pub last_full_success: Option<SystemTime>,
    pub last_full_success_age: Option<Duration>,
    pub next_refresh_at: Option<SystemTime>,
    /// End of the account-wide Retry-After/backoff gate while it is future.
    pub retry_after_until: Option<SystemTime>,
    pub error: Option<GoogleAccountError>,
    pub storage_error: Option<StorageFailure>,
}

impl GoogleAccountView {
    /// The live session target of this account; commands and drafts formed
    /// against an older generation fail `CalendarSession::is_current`.
    pub fn calendar_session(&self) -> CalendarSession {
        CalendarSession::new(
            CalendarAccountKey::Google(self.account.clone()),
            self.session,
        )
    }
}

impl fmt::Debug for GoogleAccountView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAccountView")
            .field("account", &self.account)
            .field("session", &self.session)
            .field("calendars", &self.calendars.len())
            .field("auth_state", &self.auth_state)
            .field("paused", &self.paused)
            .field("interval_minutes", &self.interval_minutes)
            .field("deleting", &self.deleting)
            .field("in_flight", &self.in_flight)
            .field("last_attempt_at", &self.last_attempt_at)
            .field("last_full_success", &self.last_full_success)
            .field("last_full_success_age", &self.last_full_success_age)
            .field("next_refresh_at", &self.next_refresh_at)
            .field("retry_after_until", &self.retry_after_until)
            .field("error", &self.error)
            .field("storage_error", &self.storage_error)
            .finish()
    }
}
/// The immutable last view for T-007/T-008. The value is behind an `Arc`;
/// a new version is a new complete snapshot.
#[derive(Clone)]
pub struct CalendarView {
    pub version: u64,
    /// Moment at which `last_success_age` and `retry_after_until` were computed.
    pub sampled_at: SystemTime,
    /// The verified week binding, or `None` when the calendar projection is hidden.
    pub zone: Option<CalendarZone>,
    /// Shared Paper options (gap and weekday placement), editable without accounts.
    pub appearance: CalendarAppearance,
    /// Saved per-calendar styles whose owner identity matches this view.
    pub styles: Vec<CalendarStyleView>,
    /// Result receipt of the latest processed appearance command. The scalar
    /// request id is preserved through every later publication; it is not a
    /// clock value and contains no profile data.
    pub appearance_receipt: Option<AppearanceReceipt>,
    pub profiles: Vec<ProfileView>,
    /// Minimal Google branch for the synthetic view and T-006 projection:
    /// live session, provider-typed calendar keys, labels, selection/visibility,
    /// week binding and dated instances. No Yandex profile fields are mirrored.
    pub google_accounts: Vec<GoogleAccountView>,
    /// Latest command-level problem, if any.
    pub notice: Option<ViewNotice>,
}

impl CalendarView {
    pub fn profile(&self, id: ProfileId) -> Option<&ProfileView> {
        self.profiles.iter().find(|p| p.profile == Some(id))
    }

    pub fn profile_by_key(&self, key: &ProfileKey) -> Option<&ProfileView> {
        self.profiles.iter().find(|p| &p.key == key)
    }

    /// Google account by its stable verified-sub key. The current session
    /// generation is in the returned view (`calendar_session`).
    pub fn google_account(&self, account: &GoogleAccountKey) -> Option<&GoogleAccountView> {
        self.google_accounts.iter().find(|a| &a.account == account)
    }

    /// The live session of a Google account currently present in this view,
    /// or None when the account is absent.
    pub fn google_session(&self, account: &GoogleAccountKey) -> Option<CalendarSession> {
        self.google_account(account).map(GoogleAccountView::calendar_session)
    }

    /// The ONE admission rule of the Google side of the frame. Selected,
    /// visible, non-empty calendars whose snapshot belongs to the verified
    /// week are admitted; a deleting account, LoginRequired, Forbidden and
    /// Unauthorized hide their data. RotationPending is not a revocation: its
    /// copy stays admissible while the refresh is in flight or its result was
    /// lost (the calendar status is InFlight or Failed accordingly).
    pub fn visible_google_calendars(&self) -> Vec<(&GoogleAccountView, &GoogleCalendarView)> {
        let Some(zone) = self.zone.as_ref() else {
            return Vec::new();
        };
        let week = zone.calendar_week();
        let mut out = Vec::new();
        for account in &self.google_accounts {
            if account.deleting || account.auth_state == GoogleAuthState::LoginRequired {
                continue;
            }
            for calendar in &account.calendars {
                if matches!(
                    calendar.status,
                    CollectionStatus::Forbidden | CollectionStatus::Unauthorized
                ) {
                    continue;
                }
                if calendar.selected
                    && calendar.visible
                    && calendar.week == Some(*week)
                    && !calendar.instances.is_empty()
                {
                    out.push((account, calendar));
                }
            }
        }
        out
    }

    /// All selected, visible, non-forbidden Yandex collections with a current-week snapshot.
    pub fn visible_calendar_collections(&self) -> Vec<(&ProfileView, &CollectionView)> {
        let mut out = Vec::new();
        for profile in &self.profiles {
            if profile.deleting || !profile.authorized {
                continue;
            }
            for collection in &profile.collections {
                if collection.selected
                    && collection.visible
                    && !collection.forbidden
                    && collection.snapshot.is_some()
                {
                    out.push((profile, collection));
                }
            }
        }
        out
    }
}

impl fmt::Debug for CalendarView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarView")
            .field("version", &self.version)
            .field("sampled_at", &self.sampled_at)
            .field("zone", &self.zone.as_ref().map(|z| z.version().get()))
            .field("appearance", &self.appearance)
            .field("styles", &self.styles.len())
            .field("appearance_receipt", &self.appearance_receipt.as_ref().map(|r| (r.request, r.outcome.is_ok())))
            .field("profiles", &self.profiles.len())
            .field("google_accounts", &self.google_accounts.len())
            .field("notice", &self.notice)
            .finish()
    }
}

// ---- pure retry policy ----------------------------------------------------

/// Delay in minutes for the given consecutive 429/503 level: 1, 2, 4, 8, 16,
/// 32 and then 60 for every further level. Level 0 means no limitation.
pub fn backoff_minutes(level: u32) -> u64 {
    if level == 0 {
        return 0;
    }
    let shift = level.saturating_sub(1).min(16);
    (1u64 << shift).min(60)
}

/// Deadline of the next attempt after a 429/503: the account-wide
/// exponential delay for `level`, never earlier than the server Retry-After.
pub fn rate_limit_deadline(level: u32, now: SystemTime, retry_after: Option<RetryAfter>) -> SystemTime {
    let base = add_duration(now, Duration::from_secs(backoff_minutes(level) * 60));
    match retry_after {
        Some(hint) => {
            let hinted = add_duration(now, hint.wait_from(now));
            if hinted > base { hinted } else { base }
        }
        None => base,
    }
}

/// Deadline of the next Google attempt after a 429/403-quota/5xx: the same
/// account-wide exponential delay 1, 2, 4, 8, 16, 32, 60 minutes, never earlier
/// than the server's Google Retry-After (seconds or HTTP-date).
pub fn google_rate_limit_deadline(
    level: u32,
    now: SystemTime,
    retry_after: Option<GoogleRetryAfter>,
) -> SystemTime {
    let base = add_duration(now, Duration::from_secs(backoff_minutes(level) * 60));
    match retry_after {
        Some(hint) => {
            let now_utc: DateTime<Utc> = now.into();
            let hinted = add_duration(now, hint.delay_from(now_utc));
            if hinted > base { hinted } else { base }
        }
        None => base,
    }
}

/// The retry hint of a Google Calendar answer that means an account-wide
/// account delay (403 quota reasons, 429, any 5xx). Other errors (transport,
/// malformed page, access loss, 404) are not a delay signal.
pub fn google_rate_limit_hint(error: &GoogleCalendarError) -> Option<Option<GoogleRetryAfter>> {
    match error {
        GoogleCalendarError::QuotaExceeded { retry_after }
        | GoogleCalendarError::RateLimited { retry_after } => Some(*retry_after),
        GoogleCalendarError::Server { retry_after, .. } => Some(*retry_after),
        _ => None,
    }
}

fn add_duration(now: SystemTime, wait: Duration) -> SystemTime {
    if let Some(deadline) = now.checked_add(wait) {
        return deadline;
    }
    // Saturating fallback instead of wrapping into an immediate retry.
    let mut seconds = wait.as_secs();
    loop {
        seconds /= 2;
        if let Some(deadline) = now.checked_add(Duration::from_secs(seconds)) {
            return deadline;
        }
        if seconds == 0 {
            return now;
        }
    }
}

// ---- private state --------------------------------------------------------

#[derive(Clone)]
struct InFlight {
    epoch: u64,
    /// `None` for a discovery request, `Some(href)` for a collection refresh.
    href: Option<String>,
}

enum Stage {
    Discovery,
    Refresh(VecDeque<Url>),
}

struct Cycle {
    stage: Stage,
    /// At least one step of this cycle failed (so it is not a full success).
    failed: bool,
}

// ---- Google runtime state -----------------------------------------------

/// What to retry after a successful shared token refresh.
#[derive(Clone)]
enum GoogleRetry {
    List,
    Events(GoogleCalendarId),
}

#[derive(Clone)]
enum GoogleOpKind {
    List,
    Events(GoogleCalendarId),
    Refresh(GoogleRetry),
}

#[derive(Clone)]
struct GoogleInFlight {
    epoch: u64,
    generation: u64,
    kind: GoogleOpKind,
}

/// Per-account Google sync state of the single owner (not persisted).
struct GoogleRuntime {
    /// Ephemeral live-session generation; a new login/reconnect gets a new one.
    generation: u64,
    next_auto: Option<SystemTime>,
    manual_due: bool,
    pending_manual: bool,
    backoff_level: u32,
    backoff_until: Option<SystemTime>,
    last_attempt_at: Option<SystemTime>,
    last_error: Option<GoogleAccountError>,
    storage_error: Option<StorageFailure>,
    queue: VecDeque<GoogleCalendarId>,
    cycling: bool,
    failed: bool,
    /// One shared token refresh per account per cycle.
    refresh_used: bool,
    op: Option<GoogleInFlight>,
    calendar_errors: BTreeMap<GoogleCalendarId, GoogleCalendarError>,
    calendar_attempts: BTreeMap<GoogleCalendarId, SystemTime>,
}

impl GoogleRuntime {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            next_auto: None,
            manual_due: false,
            pending_manual: false,
            backoff_level: 0,
            backoff_until: None,
            last_attempt_at: None,
            last_error: None,
            storage_error: None,
            queue: VecDeque::new(),
            cycling: false,
            failed: false,
            refresh_used: false,
            op: None,
            calendar_errors: BTreeMap::new(),
            calendar_attempts: BTreeMap::new(),
        }
    }
}

#[derive(Default, Clone)]
struct CollectionRuntime {
    last_attempt_at: Option<SystemTime>,
    last_success_at: Option<SystemTime>,
}

#[derive(Default)]
struct Runtime {
    next_auto: Option<SystemTime>,
    /// Start the next cycle even if the account is paused (explicit manual action).
    manual_due: bool,
    /// A manual refresh arrived while a cycle was active; only one is remembered.
    pending_manual: bool,
    backoff_level: u32,
    backoff_until: Option<SystemTime>,
    cycle: Option<Cycle>,
    op: Option<InFlight>,
    recovering: bool,
    last_attempt_at: Option<SystemTime>,
    last_error: Option<CalendarError>,
    storage_error: Option<StorageFailure>,
    collections: BTreeMap<String, CollectionRuntime>,
}

struct WorkResult {
    epoch: u64,
    kind: WorkKind,
}

enum WorkKind {
    Refresh {
        ticket: RefreshTicket,
        outcome: Result<CalendarQueryResult, CalendarError>,
    },
    Discovery {
        ticket: DiscoveryTicket,
        outcome: Result<YandexDiscovery, CalendarError>,
    },
    GoogleList {
        account: GoogleAccountKey,
        generation: u64,
        outcome: Result<Vec<GoogleCalendarEntry>, GoogleCalendarError>,
    },
    GoogleEvents {
        ticket: GoogleCalendarRefreshTicket,
        generation: u64,
        outcome: Result<Vec<GoogleDatedInstance>, GoogleCalendarError>,
    },
    GoogleRefresh {
        ticket: GoogleTokenRefreshTicket,
        generation: u64,
        outcome: Result<GoogleBoundTokens, GoogleLoginError>,
    },
    GoogleLogin {
        attempt: u64,
        outcome: Result<GoogleBoundTokens, GoogleLoginError>,
    },
}

enum Command {
    Login(Credentials),
    Disconnect(ProfileKey),
    RetryDisconnect(ProfileKey),
    SetPaused { profile: ProfileId, paused: bool },
    SetInterval { profile: ProfileId, minutes: u32 },
    SetSelected { profile: ProfileId, href: Url, selected: bool },
    SetVisible { profile: ProfileId, href: Url, visible: bool },
    SetAppearance(AppearanceUpdate),
    Refresh { profile: ProfileId },
    SetZone(Option<CalendarZone>),
    Wake,
    /// Test-only direct adoption of verified tokens. Production uses the
    /// login/reauthorize commands below.
    #[cfg(test)]
    GoogleConnect(GoogleBoundTokens),
    /// Start the single interactive Google sign-in: None = new account,
    /// Some(session) = reauthorization of that live account session.
    GoogleLoginStart {
        attempt: u64,
        cancel: GoogleLoginCancel,
        session: Option<CalendarSession>,
    },
    /// Cancel the attempt with this id; a late result is then ignored.
    GoogleLoginCancel { attempt: u64 },
    GoogleDisconnect(CalendarSession),
    GoogleRetryDisconnect(CalendarSession),
    GoogleSetPaused { session: CalendarSession, paused: bool },
    GoogleSetInterval { session: CalendarSession, minutes: u32 },
    GoogleSetSelected { target: CalendarCollectionTarget, selected: bool },
    GoogleSetVisible { target: CalendarCollectionTarget, visible: bool },
    GoogleSetStyle { target: CalendarCollectionTarget, style: CalendarStyle },
    GoogleRefresh { session: CalendarSession },
    GoogleSignOut(CalendarSession),
}

enum Event {
    Command(Command),
    Result(WorkResult),
    Wake,
    Shutdown,
}

/// A single-owner handle around the bounded mailbox and the last view.
pub struct CalendarCoordinator {
    sender: SyncSender<Event>,
    shared: Arc<Mutex<Arc<CalendarView>>>,
    /// Secret-free status/receipt of the single interactive Google sign-in.
    google_login: Arc<GoogleLoginControl>,
    stopping: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl CalendarCoordinator {
    /// Start the coordinator over an already opened vault with the default
    /// system clock and no view notification.
    pub fn start(vault: CalendarVault) -> Self {
        Self::start_with(vault, CoordinatorConfig::default())
    }

    /// Start the coordinator with an injected clock and/or notification sink.
    pub fn start_with(vault: CalendarVault, config: CoordinatorConfig) -> Self {
        let (sender, receiver) = sync_channel(EVENT_QUEUE_CAPACITY);
        let shared = Arc::new(Mutex::new(Arc::new(CalendarView {
            version: 1,
            sampled_at: config.clock.now(),
            zone: None,
            appearance: CalendarAppearance::default(),
            styles: Vec::new(),
            appearance_receipt: None,
            profiles: Vec::new(),
            google_accounts: Vec::new(),
            notice: None,
        })));
        let stopping = Arc::new(AtomicBool::new(false));
        let google_login = Arc::new(GoogleLoginControl::new(sender.clone()));
        let now = config.clock.now();
        let mut owner = Owner {
            vault,
            clock: config.clock,
            notify: config.notify,
            google: config.google,
            shared: shared.clone(),
            sender: sender.clone(),
            version: 1,
            epoch: 0,
            zone: None,
            runtimes: BTreeMap::new(),
            google_runtimes: BTreeMap::new(),
            next_google_generation: 1,
            google_login: google_login.clone(),
            notice: None,
            appearance_receipt: None,
            stopping: stopping.clone(),
            dirty: true,
        };
        owner.adopt_existing_profiles(now);
        owner.adopt_existing_google(now);
        {
            let initial = Arc::new(owner.build_view(now));
            *shared.lock().unwrap() = initial;
        }
        let handle = thread::Builder::new()
            .name("w-clock-calendar-coordinator".to_owned())
            .spawn(move || owner.run(receiver))
            .expect("coordinator thread");
        Self {
            sender,
            shared,
            google_login,
            stopping,
            join: Mutex::new(Some(handle)),
        }
    }

    /// The immutable last view. Cheap: it clones the `Arc`.
    pub fn view(&self) -> Arc<CalendarView> {
        self.shared.lock().unwrap().clone()
    }

    /// Version of the last view (also the payload of the notification).
    pub fn version(&self) -> u64 {
        self.shared.lock().unwrap().version
    }

    /// Log in an account (or refresh its access) and start discovery.
    pub fn login(&self, credentials: Credentials) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::Login(credentials)))
    }

    /// Disconnect one account: its answers are invalidated first, then its
    /// local data is removed. `Ok` of this method only means the command was
    /// queued; the view tells whether the write was confirmed.
    pub fn disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::Disconnect(key)))
    }

    /// Retry a disconnect whose final write failed.
    pub fn retry_disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::RetryDisconnect(key)))
    }

    /// Persist the per-account pause flag.
    pub fn set_paused(&self, profile: ProfileId, paused: bool) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::SetPaused { profile, paused }))
    }

    /// Persist the per-account refresh interval in minutes (1..=1440).
    pub fn set_interval_minutes(&self, profile: ProfileId, minutes: u32) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::SetInterval { profile, minutes }))
    }

    /// Subscribe or unsubscribe a collection (independent of visibility).
    pub fn set_selected(&self, profile: ProfileId, href: Url, selected: bool) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::SetSelected { profile, href, selected }))
    }

    /// Change only the display visibility preference.
    pub fn set_visible(&self, profile: ProfileId, href: Url, visible: bool) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::SetVisible { profile, href, visible }))
    }

    /// Save shared appearance and per-calendar visibility/colour/thickness in
    /// one atomic vault write. `Ok` only means the command was queued; the
    /// dialog confirms the save when the next view matches the update.
    pub fn set_appearance(&self, update: AppearanceUpdate) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::SetAppearance(update)))
    }

    /// Manual refresh of an account: a full cycle now, coalesced with a cycle
    /// already in flight. Pause does not forbid it; 401 and limits do.
    pub fn refresh_now(&self, profile: ProfileId) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::Refresh { profile }))
    }

    /// Manual retry after an error. Same rules as `refresh_now`: it never
    /// bypasses a 401 or a Retry-After/backoff deadline.
    pub fn retry_now(&self, profile: ProfileId) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::Refresh { profile }))
    }

    // ---- Google commands (T-005) ---------------------------------------

    /// Test seam only: adopt verified tokens directly, bypassing the login
    /// contract. Production callers use `google_login` / `google_reauth`.
    #[cfg(test)]
    pub fn google_connect(&self, tokens: GoogleBoundTokens) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleConnect(tokens)))
    }

    /// Start one interactive Google sign-in for a new account. Returns a handle
    /// with the unique attempt id and the shared cancel flag immediately; one
    /// sign-in may run at a time (a second start is `Busy` and leaves the first
    /// attempt untouched).
    pub fn google_login(&self) -> Result<GoogleLoginHandle, GoogleLoginStartError> {
        self.start_google_login(None)
    }

    /// Start reauthorization of the live account addressed by `session`. The
    /// generation is checked synchronously against the published view (stale ->
    /// `StaleSession`) and again by the owner.
    pub fn google_reauth(
        &self,
        session: CalendarSession,
    ) -> Result<GoogleLoginHandle, GoogleLoginStartError> {
        let CalendarAccountKey::Google(account) = &session.account else {
            return Err(GoogleLoginStartError::StaleSession);
        };
        let current = {
            let view = self.shared.lock().unwrap().clone();
            view.google_account(account)
                .map(|current| current.session == session.generation)
                .unwrap_or(false)
        };
        if !current {
            return Err(GoogleLoginStartError::StaleSession);
        }
        self.start_google_login(Some(session))
    }

    fn start_google_login(
        &self,
        session: Option<CalendarSession>,
    ) -> Result<GoogleLoginHandle, GoogleLoginStartError> {
        if self.stopping.load(Ordering::SeqCst) {
            return Err(GoogleLoginStartError::Stopped);
        }
        let target = match &session {
            None => None,
            Some(session) => match &session.account {
                CalendarAccountKey::Google(account) => Some(account.clone()),
                _ => return Err(GoogleLoginStartError::StaleSession),
            },
        };
        let (attempt, cancel) = self.google_login.begin(target)?;
        let cancel_for_command = cancel.clone();
        match self.send(Event::Command(Command::GoogleLoginStart {
            attempt,
            cancel: cancel_for_command,
            session,
        })) {
            Ok(()) => Ok(GoogleLoginHandle {
                attempt,
                cancel,
                control: self.google_login.clone(),
            }),
            Err(CommandRejected::Full) => {
                self.google_login.abort_begin(attempt);
                Err(GoogleLoginStartError::Full)
            }
            Err(CommandRejected::Stopped) => {
                self.google_login.abort_begin(attempt);
                Err(GoogleLoginStartError::Stopped)
            }
        }
    }

    /// Cancel the sign-in attempt with this id if it is still active. Fully
    /// synchronous: sets the shared flag and receipt without the mailbox.
    pub fn google_cancel_login(&self, attempt: u64) -> bool {
        self.google_login.cancel_attempt(attempt)
    }

    /// Secret-free state and receipt of the single interactive Google sign-in.
    pub fn google_login_view(&self) -> GoogleLoginView {
        self.google_login.view()
    }

    /// Local-only disconnect of a live session: hides the account at once and
    /// deletes only its local data. A stale session generation is refused.
    pub fn google_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleDisconnect(session)))
    }

    /// Retry a Google disconnect whose final write failed.
    pub fn google_retry_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleRetryDisconnect(session)))
    }

    /// Persist the per-account pause flag (no automatic requests while paused).
    pub fn google_set_paused(&self, session: CalendarSession, paused: bool) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleSetPaused { session, paused }))
    }

    /// Persist the per-account refresh interval in minutes (1..=1440).
    pub fn google_set_interval_minutes(&self, session: CalendarSession, minutes: u32) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleSetInterval { session, minutes }))
    }

    /// Subscribe or unsubscribe one Google calendar (independent of visibility).
    pub fn google_set_selected(&self, target: CalendarCollectionTarget, selected: bool) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleSetSelected { target, selected }))
    }

    /// Change only the display visibility of a Google calendar.
    pub fn google_set_visible(&self, target: CalendarCollectionTarget, visible: bool) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleSetVisible { target, visible }))
    }

    /// Persist the colour and thickness of one Google calendar. The next view
    /// carries it in `CalendarView::styles` under the Google stable key.
    pub fn google_set_style(&self, target: CalendarCollectionTarget, style: CalendarStyle) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleSetStyle { target, style }))
    }

    /// Manual Google refresh: a full cycle now, coalesced with a cycle already
    /// in flight. Pause does not forbid it; 401 and limits do.
    pub fn google_refresh_now(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleRefresh { session }))
    }

    /// Manual retry after an error. Same rules as `google_refresh_now`: it
    /// never bypasses a 401, a lost refresh or a Retry-After deadline.
    pub fn google_retry_now(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleRefresh { session }))
    }

    /// Sign out locally without deleting the account: tokens and snapshots are
    /// hidden at once and a new interactive sign-in is required. In-flight
    /// answers of this account become stale and a pending login is cancelled.
    pub fn google_sign_out(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::GoogleSignOut(session)))
    }

    /// Set the verified week/zone binding. `None` hides the calendar
    /// projection. A changed version — even one with an equal UTC offset —
    /// invalidates every outstanding answer of every profile.
    pub fn set_zone(&self, zone: Option<CalendarZone>) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::SetZone(zone)))
    }

    /// Tell the coordinator that time may have advanced (timer, wake, date
    /// change). It re-reads the injected clock and starts due cycles.
    pub fn tick(&self) -> Result<(), CommandRejected> {
        self.send(Event::Wake)
    }

    /// Resume after sleep / a clock jump: every outstanding Yandex or Google
    /// request (including an in-flight token refresh) becomes stale, its answer
    /// is refused, and eligible accounts are scheduled immediately. Call it on
    /// WM_POWERBROADCAST resume and WM_TIMECHANGE/WM_SETTINGCHANGE together
    /// with the usual zone re-verification.
    pub fn wake(&self) -> Result<(), CommandRejected> {
        self.send(Event::Command(Command::Wake))
    }

    /// Stop the owner loop and refuse new work. Does not join and never waits
    /// for a network request.
    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let _ = self.sender.try_send(Event::Shutdown);
    }

    /// Wait until the owner loop has finished (tests, process exit). It never
    /// waits for a network worker: those threads are detached.
    pub fn join_owner(&self) {
        let handle = self.join.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }

    fn send(&self, event: Event) -> Result<(), CommandRejected> {
        if self.stopping.load(Ordering::SeqCst) {
            return Err(CommandRejected::Stopped);
        }
        match self.sender.try_send(event) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(CommandRejected::Full),
            Err(TrySendError::Disconnected(_)) => Err(CommandRejected::Stopped),
        }
    }
}

impl Drop for CalendarCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---- the owner thread -----------------------------------------------------

struct Owner {
    vault: CalendarVault,
    clock: Arc<dyn CalendarClock>,
    notify: Option<ViewNotify>,
    /// Injected Google network seam; `None` = no Google networking at all.
    google: Option<Arc<dyn GoogleSync>>,
    shared: Arc<Mutex<Arc<CalendarView>>>,
    sender: SyncSender<Event>,
    version: u64,
    epoch: u64,
    zone: Option<CalendarZone>,
    runtimes: BTreeMap<ProfileId, Runtime>,
    google_runtimes: BTreeMap<GoogleAccountKey, GoogleRuntime>,
    next_google_generation: u64,
    google_login: Arc<GoogleLoginControl>,
    notice: Option<ViewNotice>,
    /// Latest appearance command receipt, kept until another is processed.
    appearance_receipt: Option<AppearanceReceipt>,
    stopping: Arc<AtomicBool>,
    dirty: bool,
}

impl Owner {
    fn adopt_existing_profiles(&mut self, now: SystemTime) {
        let ids = self.vault.store().profiles();
        for id in ids {
            let settings = self
                .vault
                .profile_key(id)
                .and_then(|key| self.vault.settings(&key));
            let Some(settings) = settings else { continue };
            let authorized = self.vault.store().is_authorized(id).unwrap_or(false);
            let rt = Runtime {
                recovering: settings.unfinished,
                next_auto: if authorized && !settings.paused && !settings.deleting {
                    Some(now)
                } else {
                    None
                },
                ..Runtime::default()
            };
            self.runtimes.insert(id, rt);
        }
        // A deleting profile has no store id any more; a stale runtime cannot exist.
    }

    fn grant_google_generation(&mut self) -> u64 {
        let generation = self.next_google_generation;
        self.next_google_generation = self.next_google_generation.wrapping_add(1).max(1);
        generation
    }

    /// Restored Google accounts get a fresh ephemeral generation and, when
    /// they are active, unpaused and a transport is configured, a due cycle.
    fn adopt_existing_google(&mut self, now: SystemTime) {
        let keys: Vec<GoogleAccountKey> = self
            .vault
            .google_accounts()
            .into_iter()
            .map(|state| state.account.clone())
            .collect();
        for account in keys {
            let active = match self.vault.google_account(&account) {
                Some(state) => {
                    state.auth_state == GoogleAuthState::Active
                        && !state.paused
                        && !state.deleting
                }
                None => continue,
            };
            let generation = self.grant_google_generation();
            let mut rt = GoogleRuntime::new(generation);
            if active && self.google.is_some() {
                rt.next_auto = Some(now);
            }
            self.google_runtimes.insert(account, rt);
        }
    }

    fn run(mut self, receiver: Receiver<Event>) {
        loop {
            if self.stopping.load(Ordering::SeqCst) {
                break;
            }
            let now = self.clock.now();
            self.tick(now);
            self.dirty = true;
            self.publish(now);
            if self.stopping.load(Ordering::SeqCst) {
                break;
            }
            let timeout = self.next_timeout(now);
            let event = match timeout {
                Some(wait) => match receiver.recv_timeout(wait) {
                    Ok(event) => Some(event),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match receiver.recv() {
                    Ok(event) => Some(event),
                    Err(_) => break,
                },
            };
            match event {
                Some(Event::Shutdown) => break,
                Some(event) => {
                    self.handle_event(event);
                    let mut shutdown = false;
                    while let Ok(event) = receiver.try_recv() {
                        if matches!(event, Event::Shutdown) {
                            shutdown = true;
                            break;
                        }
                        self.handle_event(event);
                    }
                    if shutdown {
                        break;
                    }
                }
                None => {}
            }
        }
        // A shutdown while a sign-in worker is pending cancels it: its late
        // result can never be accepted by a stopped coordinator.
        self.cancel_google_login_on_exit();
    }

    fn handle_event(&mut self, event: Event) {
        if self.stopping.load(Ordering::SeqCst) {
            return;
        }
        let now = self.clock.now();
        match event {
            Event::Command(command) => self.handle_command(command, now),
            Event::Result(result) => self.handle_result(result, now),
            Event::Wake => {}
            Event::Shutdown => {}
        }
        self.dirty = true;
    }

    fn publish(&mut self, now: SystemTime) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.version = self.version.wrapping_add(1);
        let view = Arc::new(self.build_view(now));
        *self.shared.lock().unwrap() = view;
        if let Some(notify) = &self.notify {
            notify(self.version);
        }
    }

    fn next_timeout(&self, now: SystemTime) -> Option<Duration> {
        let mut earliest: Option<SystemTime> = None;
        for rt in self.runtimes.values() {
            if rt.op.is_some() || rt.cycle.is_some() {
                continue;
            }
            let Some(due) = rt.next_auto else { continue };
            earliest = Some(match earliest {
                Some(current) if current <= due => current,
                _ => due,
            });
        }
        for rt in self.google_runtimes.values() {
            if rt.op.is_some() || rt.cycling {
                continue;
            }
            let Some(due) = rt.next_auto else { continue };
            earliest = Some(match earliest {
                Some(current) if current <= due => current,
                _ => due,
            });
        }
        earliest.map(|due| due.duration_since(now).unwrap_or(Duration::ZERO))
    }

    fn tick(&mut self, now: SystemTime) {
        let ids: Vec<ProfileId> = self.runtimes.keys().copied().collect();
        for id in ids {
            self.tick_profile(id, now);
        }
        let accounts: Vec<GoogleAccountKey> = self.google_runtimes.keys().cloned().collect();
        for account in accounts {
            self.tick_google_account(&account, now);
        }
    }

    fn tick_profile(&mut self, id: ProfileId, now: SystemTime) {
        let (due, manual_due) = match self.runtimes.get(&id) {
            Some(rt) if rt.op.is_none() && rt.cycle.is_none() => match rt.next_auto {
                Some(due) => (due, rt.manual_due),
                None => return,
            },
            _ => return,
        };
        if due > now {
            return;
        }
        if !self.vault.store().is_authorized(id).unwrap_or(false) {
            if let Some(rt) = self.runtimes.get_mut(&id) {
                rt.next_auto = None;
                rt.manual_due = false;
            }
            return;
        }
        if let Some(gate) = self.gate_until(id) {
            if gate > now {
                if let Some(rt) = self.runtimes.get_mut(&id) {
                    rt.next_auto = Some(gate);
                }
                return;
            }
        }
        let paused = self
            .vault
            .profile_key(id)
            .and_then(|key| self.vault.settings(&key))
            .map(|settings| settings.paused)
            .unwrap_or(true);
        if paused && !manual_due {
            if let Some(rt) = self.runtimes.get_mut(&id) {
                rt.next_auto = None;
            }
            return;
        }
        if self.zone.is_none() {
            if let Some(rt) = self.runtimes.get_mut(&id) {
                rt.next_auto = None;
                rt.manual_due = false;
            }
            return;
        }
        if let Some(rt) = self.runtimes.get_mut(&id) {
            rt.next_auto = None;
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.cycle = Some(Cycle {
                stage: Stage::Discovery,
                failed: false,
            });
        }
        self.dispatch_discovery(id, now);
    }

    fn gate_until(&self, id: ProfileId) -> Option<SystemTime> {
        let rt = self.runtimes.get(&id)?;
        let store_gate = self.vault.store().retry_until(id);
        match (rt.backoff_until, store_gate) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn interval(&self, id: ProfileId) -> Duration {
        let minutes = self
            .vault
            .profile_key(id)
            .and_then(|key| self.vault.settings(&key))
            .map(|settings| settings.interval_minutes)
            .unwrap_or(super::vault::DEFAULT_INTERVAL_MINUTES);
        Duration::from_secs(u64::from(minutes) * 60)
    }

    fn paused(&self, id: ProfileId) -> bool {
        self.vault
            .profile_key(id)
            .and_then(|key| self.vault.settings(&key))
            .map(|settings| settings.paused)
            .unwrap_or(true)
    }

    // ---- commands -------------------------------------------------------

    fn handle_command(&mut self, command: Command, now: SystemTime) {
        match command {
            Command::Login(credentials) => self.cmd_login(credentials, now),
            Command::Disconnect(key) => self.cmd_disconnect(key),
            Command::RetryDisconnect(key) => self.cmd_retry_disconnect(key),
            Command::SetPaused { profile, paused } => self.cmd_set_paused(profile, paused, now),
            Command::SetInterval { profile, minutes } => self.cmd_set_interval(profile, minutes, now),
            Command::SetSelected { profile, href, selected } => {
                self.cmd_set_selected(profile, href, selected, now)
            }
            Command::SetVisible { profile, href, visible } => {
                self.cmd_set_visible(profile, href, visible)
            }
            Command::SetAppearance(update) => self.cmd_set_appearance(&update, now),
            Command::Refresh { profile } => self.cmd_refresh(profile, now),
            Command::SetZone(zone) => self.cmd_set_zone(zone, now),
            Command::Wake => self.cmd_wake(now),
            #[cfg(test)]
            Command::GoogleConnect(tokens) => self.cmd_google_connect(tokens, now),
            Command::GoogleLoginStart { attempt, cancel, session } => {
                self.cmd_google_login_start(attempt, cancel, session, now)
            }
            Command::GoogleLoginCancel { attempt } => self.cmd_google_login_cancel(attempt),
            Command::GoogleDisconnect(session) => self.cmd_google_disconnect(&session, now),
            Command::GoogleRetryDisconnect(session) => {
                self.cmd_google_retry_disconnect(&session, now)
            }
            Command::GoogleSetPaused { session, paused } => {
                self.cmd_google_set_paused(&session, paused, now)
            }
            Command::GoogleSetInterval { session, minutes } => {
                self.cmd_google_set_interval(&session, minutes, now)
            }
            Command::GoogleSetSelected { target, selected } => {
                self.cmd_google_set_selected(&target, selected, now)
            }
            Command::GoogleSetVisible { target, visible } => {
                self.cmd_google_set_visible(&target, visible, now)
            }
            Command::GoogleSetStyle { target, style } => {
                self.cmd_google_set_style(&target, style, now)
            }
            Command::GoogleRefresh { session } => self.cmd_google_refresh(&session, now),
            Command::GoogleSignOut(session) => self.cmd_google_sign_out(&session, now),
        }
        self.dirty = true;
    }

    fn note(&mut self, error: &VaultError, now: SystemTime) {
        self.notice = Some(ViewNotice {
            at: now,
            text: error.to_string(),
        });
    }

    fn cmd_login(&mut self, credentials: Credentials, now: SystemTime) {
        match self.vault.login(credentials) {
            Ok(id) => {
                if let Some(zone) = self.zone.clone() {
                    let week = *zone.calendar_week();
                    if let Err(error) = self.vault.set_week(id, &week) {
                        self.note(&error, now);
                    }
                }
                let rt = self.runtimes.entry(id).or_default();
                rt.cycle = None;
                rt.pending_manual = false;
                rt.manual_due = true;
                rt.next_auto = Some(now);
                // Re-login must not reset the account-wide 429/503 backoff:
                // only a fully successful cycle does that. The gate below in
                // tick_profile keeps the deadline and the level intact.
                rt.last_error = None;
                rt.storage_error = None;
            }
            Err(error) => self.note(&error, now),
        }
    }

    fn cmd_disconnect(&mut self, key: ProfileKey) {
        if let Some(id) = self.vault.profile_id(&key) {
            self.runtimes.remove(&id);
        }
        if let Err(error) = self.vault.disconnect(&key) {
            let now = self.clock.now();
            self.note(&error, now);
        }
    }

    fn cmd_retry_disconnect(&mut self, key: ProfileKey) {
        if let Err(error) = self.vault.retry_disconnect(&key) {
            let now = self.clock.now();
            self.note(&error, now);
        }
    }

    fn cmd_set_paused(&mut self, id: ProfileId, paused: bool, now: SystemTime) {
        let Some(key) = self.vault.profile_key(id) else {
            return;
        };
        let changed = self
            .vault
            .settings(&key)
            .map(|settings| settings.paused != paused)
            .unwrap_or(false);
        if let Err(error) = self.vault.set_paused(&key, paused) {
            self.note(&error, now);
            return;
        }
        if changed {
            if let Some(rt) = self.runtimes.get_mut(&id) {
                if paused {
                    rt.next_auto = None;
                    rt.manual_due = false;
                    rt.cycle = None;
                } else {
                    rt.next_auto = Some(now);
                }
            }
        }
    }

    fn cmd_set_interval(&mut self, id: ProfileId, minutes: u32, now: SystemTime) {
        let Some(key) = self.vault.profile_key(id) else {
            return;
        };
        let changed = self
            .vault
            .settings(&key)
            .map(|settings| settings.interval_minutes != minutes)
            .unwrap_or(false);
        if let Err(error) = self.vault.set_interval_minutes(&key, minutes) {
            self.note(&error, now);
            return;
        }
        if changed {
            let paused = self.paused(id);
            if let Some(rt) = self.runtimes.get_mut(&id) {
                if rt.op.is_none() && rt.cycle.is_none() && rt.next_auto.is_some() && !paused {
                    rt.next_auto = Some(add_duration(now, Duration::from_secs(u64::from(minutes) * 60)));
                }
            }
        }
    }

    fn cmd_set_selected(&mut self, id: ProfileId, href: Url, selected: bool, now: SystemTime) {
        let changed = self
            .vault
            .store()
            .calendars(id)
            .ok()
            .and_then(|list| list.into_iter().find(|calendar| calendar.href == href))
            .map(|calendar| calendar.selected != selected)
            .unwrap_or(false);
        if let Err(error) = self.vault.set_selected(id, &href, selected) {
            self.note(&error, now);
            return;
        }
        if changed {
            let paused = self.paused(id);
            if let Some(rt) = self.runtimes.get_mut(&id) {
                rt.cycle = None;
                if !selected {
                    rt.collections.remove(href.as_str());
                }
                // set_selected changed the store generation: old answers are
                // stale, so the next cycle starts from now (unless paused).
                rt.next_auto = if paused { None } else { Some(now) };
                rt.manual_due = false;
            }
        }
    }

    fn cmd_set_visible(&mut self, id: ProfileId, href: Url, visible: bool) {
        if let Err(error) = self.vault.set_visible(id, &href, visible) {
            let now = self.clock.now();
            self.note(&error, now);
        }
    }

    fn cmd_set_appearance(&mut self, update: &AppearanceUpdate, now: SystemTime) {
        // Every Google change must still address the live session generation
        // of its account. One stale target refuses the WHOLE batch before the
        // vault is asked to write: a batch is never split into per-collection
        // commands, so nothing is partly saved.
        let stale_google = update
            .google_collections
            .iter()
            .any(|change| self.google_current_target(&change.target).is_none());
        let outcome = if stale_google {
            self.stale_google_session(now);
            Err("Сеанс Google устарел: обновите окно календарей.".to_owned())
        } else {
            match self.vault.set_appearance(update) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.note(&error, now);
                    Err(error.to_string())
                }
            }
        };
        // The receipt is keyed by the exact queued request, never a clock:
        // an identical failure at the same clock time is still a new refusal.
        self.appearance_receipt = Some(AppearanceReceipt {
            request: update.request,
            outcome,
        });
    }

    fn cmd_refresh(&mut self, id: ProfileId, now: SystemTime) {
        let Some(rt) = self.runtimes.get_mut(&id) else {
            let Some(key) = self.vault.profile_key(id) else {
                return;
            };
            let _ = key;
            return;
        };
        if rt.op.is_some() || rt.cycle.is_some() {
            rt.pending_manual = true;
        } else {
            rt.manual_due = true;
            rt.next_auto = Some(now);
        }
    }

    fn cmd_set_zone(&mut self, zone: Option<CalendarZone>, now: SystemTime) {
        let same = match (&self.zone, &zone) {
            (Some(old), Some(new)) => old.version() == new.version(),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.zone = zone;
        self.epoch = self.epoch.wrapping_add(1);
        self.cancel_google_login();
        let ids = self.vault.store().profiles();
        for id in ids {
            if let Some(zone) = self.zone.clone() {
                let week = *zone.calendar_week();
                if let Err(error) = self.vault.set_week(id, &week) {
                    self.note(&error, now);
                }
            }
            // Even when the week is equal (the zone identifier changed with
            // the same offset) every outstanding ticket must become stale.
            let _ = self.vault.store.invalidate_requests(id);
            let paused = self.paused(id);
            let authorized = self.vault.store().is_authorized(id).unwrap_or(false);
            if let Some(rt) = self.runtimes.get_mut(&id) {
                rt.cycle = None;
                rt.pending_manual = false;
                rt.manual_due = false;
                rt.next_auto = if authorized && !paused && self.zone.is_some() {
                    Some(now)
                } else {
                    None
                };
            }
        }
        self.google_after_epoch_bump(now);
    }

    // ---- Google commands, scheduling and results --------------------------

    fn cmd_wake(&mut self, now: SystemTime) {
        self.epoch = self.epoch.wrapping_add(1);
        self.cancel_google_login();
        let ids = self.vault.store().profiles();
        for id in ids {
            let _ = self.vault.store.invalidate_requests(id);
            let paused = self.paused(id);
            let authorized = self.vault.store().is_authorized(id).unwrap_or(false);
            if let Some(rt) = self.runtimes.get_mut(&id) {
                rt.cycle = None;
                rt.pending_manual = false;
                rt.manual_due = false;
                rt.next_auto = if authorized && !paused && self.zone.is_some() {
                    Some(now)
                } else {
                    None
                };
            }
        }
        self.google_after_epoch_bump(now);
    }

    /// A new epoch (week/zone change or wake): every outstanding Google ticket
    /// is invalidated, a running cycle is dropped and active accounts are due now.
    fn google_after_epoch_bump(&mut self, now: SystemTime) {
        let accounts: Vec<GoogleAccountKey> = self.google_runtimes.keys().cloned().collect();
        for account in accounts {
            let _ = self.vault.google_invalidate_requests(&account);
            let can = self.google_can_schedule(&account);
            if let Some(rt) = self.google_runtimes.get_mut(&account) {
                rt.cycling = false;
                rt.queue.clear();
                rt.failed = false;
                rt.refresh_used = false;
                rt.pending_manual = false;
                rt.manual_due = false;
                rt.next_auto = if can { Some(now) } else { None };
            }
        }
    }

    fn google_can_schedule(&self, account: &GoogleAccountKey) -> bool {
        if self.google.is_none() || self.zone.is_none() {
            return false;
        }
        match self.vault.google_account(account) {
            Some(state) => {
                state.auth_state == GoogleAuthState::Active && !state.deleting && !state.paused
            }
            None => false,
        }
    }

    fn google_interval(&self, account: &GoogleAccountKey) -> Duration {
        let minutes = self
            .vault
            .google_account(account)
            .map(|state| state.interval_minutes)
            .unwrap_or(super::vault::DEFAULT_INTERVAL_MINUTES);
        Duration::from_secs(u64::from(minutes) * 60)
    }

    // ---- Google session / login helpers ----------------------------------

    /// The live account addressed by a CalendarSession, or None when the
    /// session generation is stale (same sub after a reconnect included).
    fn google_current_account(&self, session: &CalendarSession) -> Option<GoogleAccountKey> {
        let CalendarAccountKey::Google(account) = &session.account else {
            return None;
        };
        let rt = self.google_runtimes.get(account)?;
        (rt.generation == session.generation.get()).then(|| account.clone())
    }

    fn google_current_target(
        &self,
        target: &CalendarCollectionTarget,
    ) -> Option<(GoogleAccountKey, GoogleCalendarId)> {
        let account = self.google_current_account(&target.session)?;
        let CalendarCollectionKey::Google(key) = &target.collection else {
            return None;
        };
        if key.account() != &account {
            return None;
        }
        Some((account, key.calendar_id().clone()))
    }

    fn stale_google_session(&mut self, now: SystemTime) {
        self.notice = Some(ViewNotice {
            at: now,
            text: "Сеанс Google устарел: обновите окно календарей.".to_owned(),
        });
    }

    // ---- Google commands --------------------------------------------------

    #[cfg(test)]
    fn cmd_google_connect(&mut self, tokens: GoogleBoundTokens, now: SystemTime) {
        match self.adopt_google_tokens(tokens, now) {
            Ok(_) => {}
            Err(error) => self.note(&error, now),
        }
    }

    /// Store verified tokens (login result or the test seam), start a fresh
    /// session generation and schedule the first cycle.
    fn adopt_google_tokens(
        &mut self,
        tokens: GoogleBoundTokens,
        now: SystemTime,
    ) -> Result<GoogleAccountKey, VaultError> {
        let account = self.vault.google_connect(tokens)?;
        let old = self.google_runtimes.remove(&account);
        let generation = self.grant_google_generation();
        let mut rt = GoogleRuntime::new(generation);
        if let Some(old) = old {
            rt.backoff_level = old.backoff_level;
            rt.backoff_until = old.backoff_until;
        }
        rt.manual_due = true;
        rt.next_auto = if self.google.is_some() { Some(now) } else { None };
        self.google_runtimes.insert(account.clone(), rt);
        Ok(account)
    }

    fn cmd_google_login_start(
        &mut self,
        attempt: u64,
        cancel: GoogleLoginCancel,
        session: Option<CalendarSession>,
        _now: SystemTime,
    ) {
        let Some(active) = self.google_login.active(attempt) else {
            // Cancelled synchronously before the owner accepted the command.
            return;
        };
        // The shared flag is checked before any worker is started.
        if cancel.is_cancelled() {
            self.google_login
                .finish(attempt, Err(GoogleLoginError::Cancelled));
            return;
        }
        // Revalidate the reauthorization target against the live runtime.
        let target = match session {
            None => None,
            Some(session) => match self.google_current_account(&session) {
                Some(account) => Some(account),
                None => {
                    self.google_login
                        .finish(attempt, Err(GoogleLoginError::Cancelled));
                    return;
                }
            },
        };
        if target != active.target {
            self.google_login
                .finish(attempt, Err(GoogleLoginError::Cancelled));
            return;
        }
        let Some(adapter) = self.google.clone() else {
            let error = GoogleLoginError::Configuration(
                crate::google::GoogleClientConfigError::MissingEnv,
            );
            self.google_login.finish(attempt, Err(error));
            return;
        };
        if !self.google_login.mark_accepted(attempt) {
            return;
        }
        // Reauthorization never offers the old refresh token as a fallback:
        // a parallel rotation cannot be excluded, so a response without a new
        // refresh token must fail instead of silently keeping a token that
        // may already have been rotated away.
        let previous: Option<GoogleBoundTokens> = None;
        let expected_sub = target.as_ref().map(|account| account.sub().clone());
        let sender = self.sender.clone();
        let spawned = thread::Builder::new()
            .name("w-clock-google-login".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| match &expected_sub {
                    Some(sub) => adapter.reauthorize(sub, previous.as_ref(), &cancel),
                    None => adapter.login(&cancel),
                }))
                .unwrap_or(Err(GoogleLoginError::Transport(GoogleHttpError::Other)));
                let _ = sender.send(Event::Result(WorkResult {
                    epoch: 0,
                    kind: WorkKind::GoogleLogin { attempt, outcome },
                }));
            });
        if spawned.is_err() {
            self.google_login
                .finish(attempt, Err(GoogleLoginError::Storage));
        }
    }

    fn cmd_google_login_cancel(&mut self, attempt: u64) {
        let _ = self.google_login.cancel_attempt(attempt);
    }

    /// Cancel an accepted sign-in (epoch change, wake, disconnect, sign-out).
    /// An attempt whose start command is still queued behind that event is
    /// newer than the event and is not cancelled by it.
    fn cancel_google_login(&mut self) {
        let attempt = {
            let state = self.google_login.state.lock().unwrap();
            state
                .active
                .as_ref()
                .filter(|active| active.accepted)
                .map(|active| active.attempt)
        };
        if let Some(attempt) = attempt {
            let _ = self.google_login.cancel_attempt(attempt);
        }
    }

    /// Shutdown cancels the active attempt whether or not it was accepted.
    fn cancel_google_login_on_exit(&mut self) {
        let attempt = {
            let state = self.google_login.state.lock().unwrap();
            state.active.as_ref().map(|active| active.attempt)
        };
        if let Some(attempt) = attempt {
            let _ = self.google_login.cancel_attempt(attempt);
        }
    }

    fn on_google_login_result(
        &mut self,
        attempt: u64,
        outcome: Result<GoogleBoundTokens, GoogleLoginError>,
        now: SystemTime,
    ) {
        let Some(active) = self.google_login.active(attempt) else {
            // Cancelled/superseded: even a successful worker answer is ignored.
            return;
        };
        // Check the shared flag again before applying the result.
        if active.cancel.is_cancelled() {
            self.google_login
                .finish(attempt, Err(GoogleLoginError::Cancelled));
            return;
        }
        let target = active.target.clone();
        match outcome {
            Ok(tokens) => {
                if let Some(expected) = target.as_ref() {
                    if tokens.binding().sub() != expected.sub() {
                        // Defensive: reauthorize already enforces the expected sub.
                        self.google_login
                            .finish(attempt, Err(GoogleLoginError::AccountMismatch));
                        return;
                    }
                }
                // Atomic active -> committing under the same mutex as cancel:
                // a cancel that landed after the check above still wins here;
                // once committing, cancel_attempt returns false and another
                // login is Busy. The mutex is NOT held during the vault write.
                if !self.google_login.begin_commit(attempt) {
                    self.google_login
                        .finish(attempt, Err(GoogleLoginError::Cancelled));
                    return;
                }
                match self.adopt_google_tokens(tokens, now) {
                    Ok(account) => self.google_login.finish(attempt, Ok(account)),
                    Err(error) => {
                        self.note(&error, now);
                        self.google_login
                            .finish(attempt, Err(GoogleLoginError::Storage));
                    }
                }
            }
            Err(error) => self.google_login.finish(attempt, Err(error)),
        }
    }

    fn cmd_google_disconnect(&mut self, session: &CalendarSession, now: SystemTime) {
        let Some(account) = self.google_current_account(session) else {
            self.stale_google_session(now);
            return;
        };
        self.cancel_google_login();
        // Removing the runtime invalidates every in-flight answer of this
        // account: its generation cannot match a new session of the same sub.
        self.google_runtimes.remove(&account);
        if let Err(error) = self.vault.google_disconnect(&account) {
            self.note(&error, now);
            // The vault applied the protective hide and a tombstone in memory.
            // A fresh generation exposes that tombstone without reviving the
            // old session generation.
            let generation = self.grant_google_generation();
            let mut rt = GoogleRuntime::new(generation);
            rt.failed = true;
            self.google_runtimes.insert(account, rt);
        }
    }

    fn cmd_google_retry_disconnect(&mut self, session: &CalendarSession, now: SystemTime) {
        let Some(account) = self.google_current_account(session) else {
            self.stale_google_session(now);
            return;
        };
        match self.vault.google_retry_disconnect(&account) {
            Ok(()) => {
                self.google_runtimes.remove(&account);
            }
            Err(error) => self.note(&error, now),
        }
    }

    fn cmd_google_set_paused(
        &mut self,
        session: &CalendarSession,
        paused: bool,
        now: SystemTime,
    ) {
        let Some(account) = self.google_current_account(session) else {
            self.stale_google_session(now);
            return;
        };
        let changed = self
            .vault
            .google_account(&account)
            .map(|state| state.paused != paused)
            .unwrap_or(false);
        if let Err(error) = self.vault.google_set_paused(&account, paused) {
            self.note(&error, now);
            return;
        }
        if changed {
            if let Some(rt) = self.google_runtimes.get_mut(&account) {
                if paused {
                    rt.next_auto = None;
                    rt.manual_due = false;
                    rt.pending_manual = false;
                } else if rt.op.is_none() && !rt.cycling {
                    rt.next_auto = Some(now);
                }
            }
        }
    }

    fn cmd_google_set_interval(
        &mut self,
        session: &CalendarSession,
        minutes: u32,
        now: SystemTime,
    ) {
        let Some(account) = self.google_current_account(session) else {
            self.stale_google_session(now);
            return;
        };
        let changed = self
            .vault
            .google_account(&account)
            .map(|state| state.interval_minutes != minutes)
            .unwrap_or(false);
        if let Err(error) = self.vault.google_set_interval_minutes(&account, minutes) {
            self.note(&error, now);
            return;
        }
        if changed {
            let paused = self
                .vault
                .google_account(&account)
                .map(|state| state.paused)
                .unwrap_or(true);
            if let Some(rt) = self.google_runtimes.get_mut(&account) {
                if rt.op.is_none() && !rt.cycling && rt.next_auto.is_some() && !paused {
                    rt.next_auto = Some(add_duration(
                        now,
                        Duration::from_secs(u64::from(minutes) * 60),
                    ));
                }
            }
        }
    }

    fn cmd_google_set_selected(
        &mut self,
        target: &CalendarCollectionTarget,
        selected: bool,
        now: SystemTime,
    ) {
        let Some((account, calendar_id)) = self.google_current_target(target) else {
            self.stale_google_session(now);
            return;
        };
        let calendar = GoogleCalendarKey::new(account.clone(), calendar_id.clone());
        let changed = self
            .vault
            .google_calendar(&calendar)
            .map(|state| state.selected != selected)
            .unwrap_or(false);
        if let Err(error) = self.vault.google_set_calendar_selected(&calendar, selected) {
            self.note(&error, now);
            return;
        }
        if changed {
            let paused = self
                .vault
                .google_account(&account)
                .map(|state| state.paused)
                .unwrap_or(true);
            if let Some(rt) = self.google_runtimes.get_mut(&account) {
                rt.calendar_errors.remove(&calendar_id);
                rt.cycling = false;
                rt.queue.clear();
                rt.manual_due = false;
                rt.next_auto = if paused { None } else { Some(now) };
            }
        }
    }

    fn cmd_google_set_visible(
        &mut self,
        target: &CalendarCollectionTarget,
        visible: bool,
        now: SystemTime,
    ) {
        let Some((account, calendar_id)) = self.google_current_target(target) else {
            self.stale_google_session(now);
            return;
        };
        let calendar = GoogleCalendarKey::new(account, calendar_id);
        if let Err(error) = self.vault.google_set_calendar_visible(&calendar, visible) {
            self.note(&error, now);
        }
    }

    fn cmd_google_set_style(
        &mut self,
        target: &CalendarCollectionTarget,
        style: CalendarStyle,
        now: SystemTime,
    ) {
        let Some((account, calendar_id)) = self.google_current_target(target) else {
            self.stale_google_session(now);
            return;
        };
        let calendar = GoogleCalendarKey::new(account, calendar_id);
        if let Err(error) = self.vault.google_set_calendar_style(&calendar, style) {
            self.note(&error, now);
        }
    }

    fn cmd_google_refresh(&mut self, session: &CalendarSession, now: SystemTime) {
        let Some(account) = self.google_current_account(session) else {
            self.stale_google_session(now);
            return;
        };
        let Some(rt) = self.google_runtimes.get_mut(&account) else { return };
        if rt.op.is_some() || rt.cycling {
            rt.pending_manual = true;
        } else {
            rt.manual_due = true;
            rt.next_auto = Some(now);
        }
    }

    fn cmd_google_sign_out(&mut self, session: &CalendarSession, now: SystemTime) {
        let Some(account) = self.google_current_account(session) else {
            self.stale_google_session(now);
            return;
        };
        self.cancel_google_login();
        let outcome = self.vault.google_mark_login_required(&account);
        if let Err(error) = &outcome {
            // The vault applies the protective hide in memory even when the
            // write fails; the answer is still not persisted as confirmed.
            self.note(error, now);
        }
        let generation = self.grant_google_generation();
        if let Some(rt) = self.google_runtimes.get_mut(&account) {
            rt.generation = generation;
            rt.op = None;
            rt.cycling = false;
            rt.queue.clear();
            rt.failed = true;
            rt.refresh_used = false;
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.next_auto = None;
            rt.last_error = Some(GoogleAccountError::ReauthRequired);
            if outcome.is_err() {
                rt.storage_error = Some(StorageFailure::Save);
            }
        }
    }

    fn tick_google_account(&mut self, account: &GoogleAccountKey, now: SystemTime) {
        let (due, manual_due) = match self.google_runtimes.get(account) {
            Some(rt) if rt.op.is_none() && !rt.cycling => match rt.next_auto {
                Some(due) => (due, rt.manual_due),
                None => return,
            },
            _ => return,
        };
        if due > now {
            return;
        }
        let (auth_state, paused, deleting) = match self.vault.google_account(account) {
            Some(state) => (state.auth_state, state.paused, state.deleting),
            None => return,
        };
        if deleting || auth_state != GoogleAuthState::Active {
            if let Some(rt) = self.google_runtimes.get_mut(account) {
                rt.next_auto = None;
                rt.manual_due = false;
            }
            return;
        }
        if self.google.is_none() || self.zone.is_none() {
            if let Some(rt) = self.google_runtimes.get_mut(account) {
                rt.next_auto = None;
                rt.manual_due = false;
            }
            return;
        }
        if let Some(gate) = self.google_runtimes.get(account).and_then(|rt| rt.backoff_until) {
            if gate > now {
                if let Some(rt) = self.google_runtimes.get_mut(account) {
                    rt.next_auto = Some(gate);
                }
                return;
            }
        }
        if paused && !manual_due {
            if let Some(rt) = self.google_runtimes.get_mut(account) {
                rt.next_auto = None;
            }
            return;
        }
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.next_auto = None;
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.cycling = true;
            rt.failed = false;
            rt.refresh_used = false;
            rt.queue.clear();
        }
        self.dispatch_google_list(account, now);
    }

    fn dispatch_google_list(&mut self, account: &GoogleAccountKey, now: SystemTime) {
        let Some(adapter) = self.google.clone() else {
            self.google_abort_cycle(account, now, None);
            return;
        };
        let Some(tokens) = self.vault.google_bound_tokens(account) else {
            self.google_stop(account);
            return;
        };
        let Some(generation) = self.google_runtimes.get(account).map(|rt| rt.generation) else {
            return;
        };
        let epoch = self.epoch;
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.op = Some(GoogleInFlight {
                epoch,
                generation,
                kind: GoogleOpKind::List,
            });
            rt.last_attempt_at = Some(now);
        }
        let sender = self.sender.clone();
        let account_for_work = account.clone();
        let spawned = thread::Builder::new()
            .name("w-clock-google-list".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| adapter.list_calendars(&tokens)))
                    .unwrap_or(Err(GoogleCalendarError::Transport(GoogleHttpError::Other)));
                let _ = sender.send(Event::Result(WorkResult {
                    epoch,
                    kind: WorkKind::GoogleList {
                        account: account_for_work,
                        generation,
                        outcome,
                    },
                }));
            });
        if spawned.is_err() {
            self.google_spawn_failed(account, now);
        }
    }

    fn dispatch_google_events(&mut self, account: &GoogleAccountKey, calendar_id: GoogleCalendarId, now: SystemTime) {
        let Some(adapter) = self.google.clone() else {
            self.google_abort_cycle(account, now, None);
            return;
        };
        let Some(zone) = self.zone.clone() else {
            self.google_abort_cycle(account, now, None);
            return;
        };
        let week = *zone.calendar_week();
        let ticket = match self.vault.begin_google_calendar_refresh(account, &calendar_id, &week) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.google_begin_failed(account, error, now);
                return;
            }
        };
        let Some(tokens) = self.vault.google_bound_tokens(account) else {
            self.google_stop(account);
            return;
        };
        let Some(generation) = self.google_runtimes.get(account).map(|rt| rt.generation) else {
            return;
        };
        let epoch = self.epoch;
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.op = Some(GoogleInFlight {
                epoch,
                generation,
                kind: GoogleOpKind::Events(calendar_id.clone()),
            });
            rt.last_attempt_at = Some(now);
            rt.calendar_attempts.insert(calendar_id.clone(), now);
        }
        let sender = self.sender.clone();
        let calendar_for_work = calendar_id.clone();
        let spawned = thread::Builder::new()
            .name("w-clock-google-events".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    adapter.list_events(&tokens, &calendar_for_work, week)
                }))
                .unwrap_or(Err(GoogleCalendarError::Transport(GoogleHttpError::Other)));
                let _ = sender.send(Event::Result(WorkResult {
                    epoch,
                    kind: WorkKind::GoogleEvents {
                        ticket,
                        generation,
                        outcome,
                    },
                }));
            });
        if spawned.is_err() {
            self.google_spawn_failed(account, now);
        }
    }

    fn dispatch_google_refresh(&mut self, account: &GoogleAccountKey, retry: GoogleRetry, now: SystemTime) {
        let Some(adapter) = self.google.clone() else {
            self.google_abort_cycle(account, now, None);
            return;
        };
        let (ticket, previous) = match self.vault.begin_google_token_refresh(account) {
            Ok(pair) => pair,
            Err(error) => {
                self.google_begin_failed(account, error, now);
                return;
            }
        };
        let Some(generation) = self.google_runtimes.get(account).map(|rt| rt.generation) else {
            return;
        };
        let epoch = self.epoch;
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.op = Some(GoogleInFlight {
                epoch,
                generation,
                kind: GoogleOpKind::Refresh(retry),
            });
            rt.last_attempt_at = Some(now);
        }
        let sender = self.sender.clone();
        let spawned = thread::Builder::new()
            .name("w-clock-google-refresh".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| adapter.refresh(&previous)))
                    .unwrap_or(Err(GoogleLoginError::Transport(GoogleHttpError::Other)));
                let _ = sender.send(Event::Result(WorkResult {
                    epoch,
                    kind: WorkKind::GoogleRefresh {
                        ticket,
                        generation,
                        outcome,
                    },
                }));
            });
        if spawned.is_err() {
            self.google_spawn_failed(account, now);
        }
    }

    fn google_spawn_failed(&mut self, account: &GoogleAccountKey, now: SystemTime) {
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.op = None;
            rt.storage_error = Some(StorageFailure::Begin);
        }
        self.google_abort_cycle(account, now, None);
    }

    /// A vault refusal before a request (no ticket, nothing sent).
    fn google_begin_failed(&mut self, account: &GoogleAccountKey, error: VaultError, now: SystemTime) {
        match error {
            VaultError::GoogleLoginRequired => self.google_stop(account),
            VaultError::GoogleStaleTicket => self.google_after_stale(account, now),
            VaultError::GoogleDeletionPending | VaultError::UnknownGoogleAccount => {
                self.google_stop(account)
            }
            VaultError::GoogleInvalid(_) => {
                // The calendar is no longer selected/readable: one failed step,
                // not a token loss. Continue with the rest of the cycle later.
                if let Some(rt) = self.google_runtimes.get_mut(account) {
                    rt.failed = true;
                }
                self.google_abort_cycle(account, now, None);
            }
            other => {
                if let Some(rt) = self.google_runtimes.get_mut(account) {
                    rt.storage_error = Some(StorageFailure::Begin);
                }
                self.note(&other, now);
                self.google_abort_cycle(account, now, None);
            }
        }
    }

    fn google_abort_cycle(&mut self, account: &GoogleAccountKey, now: SystemTime, retry_at: Option<SystemTime>) {
        let paused = self
            .vault
            .google_account(account)
            .map(|state| state.paused)
            .unwrap_or(true);
        let interval = self.google_interval(account);
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.cycling = false;
            rt.queue.clear();
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.next_auto = match retry_at {
                Some(time) => Some(time),
                None => {
                    if paused {
                        None
                    } else {
                        Some(add_duration(now, interval))
                    }
                }
            };
        }
    }

    /// Stop everything for one account until a new sign-in (no automatic retry).
    fn google_stop(&mut self, account: &GoogleAccountKey) {
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.cycling = false;
            rt.queue.clear();
            rt.failed = true;
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.refresh_used = false;
            rt.next_auto = None;
        }
    }

    /// The current step was invalidated (stale ticket or an epoch change).
    /// Drop the cycle and let the new generation start as soon as possible.
    fn google_after_stale(&mut self, account: &GoogleAccountKey, now: SystemTime) {
        let can = self.google_can_schedule(account);
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.cycling = false;
            rt.queue.clear();
            rt.failed = false;
            rt.refresh_used = false;
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.next_auto = if can { Some(now) } else { None };
        }
    }

    fn google_advance_queue(&mut self, account: &GoogleAccountKey, now: SystemTime) {
        let next = match self.google_runtimes.get_mut(account) {
            Some(rt) if rt.cycling => rt.queue.pop_front(),
            _ => return,
        };
        match next {
            Some(calendar_id) => self.dispatch_google_events(account, calendar_id, now),
            None => self.google_cycle_done(account, now),
        }
    }

    fn google_cycle_done(&mut self, account: &GoogleAccountKey, now: SystemTime) {
        let (auth_state, paused) = self
            .vault
            .google_account(account)
            .map(|state| (state.auth_state, state.paused))
            .unwrap_or((GoogleAuthState::LoginRequired, true));
        let interval = self.google_interval(account);
        let pending_manual = self
            .google_runtimes
            .get(account)
            .map(|rt| rt.pending_manual)
            .unwrap_or(false);
        let success = self
            .google_runtimes
            .get(account)
            .map(|rt| rt.cycling && !rt.failed)
            .unwrap_or(false);
        if success {
            let persisted = self.vault.google_set_last_full_success(account, Some(now));
            if let Some(rt) = self.google_runtimes.get_mut(account) {
                rt.last_error = None;
                rt.backoff_level = 0;
                rt.backoff_until = None;
                rt.failed = false;
                rt.storage_error = match &persisted {
                    Ok(()) => None,
                    Err(_) => Some(StorageFailure::Save),
                };
            }
        }
        let gate = self
            .google_runtimes
            .get(account)
            .and_then(|rt| rt.backoff_until)
            .filter(|gate| *gate > now);
        let schedulable = auth_state == GoogleAuthState::Active
            && !paused
            && self.zone.is_some()
            && self.google.is_some();
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.cycling = false;
            rt.queue.clear();
            rt.manual_due = false;
            rt.pending_manual = false;
            if !schedulable {
                rt.next_auto = None;
            } else if success {
                rt.next_auto = Some(add_duration(now, interval));
            } else if let Some(gate) = gate {
                rt.next_auto = Some(gate);
            } else {
                rt.next_auto = Some(add_duration(now, interval));
            }
            if pending_manual && schedulable {
                rt.manual_due = true;
                rt.next_auto = Some(now);
            }
        }
    }

    fn google_bump_backoff(&mut self, account: &GoogleAccountKey, now: SystemTime, retry_after: Option<GoogleRetryAfter>) -> SystemTime {
        let level = self
            .google_runtimes
            .get(account)
            .map(|rt| rt.backoff_level.saturating_add(1))
            .unwrap_or(1);
        let deadline = google_rate_limit_deadline(level, now, retry_after);
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.backoff_level = level;
            rt.backoff_until = Some(match rt.backoff_until {
                Some(old) if old > deadline => old,
                _ => deadline,
            });
        }
        deadline
    }

    fn google_unauthorized(&mut self, account: &GoogleAccountKey, retry: GoogleRetry, now: SystemTime) {
        let used = self
            .google_runtimes
            .get(account)
            .map(|rt| rt.refresh_used)
            .unwrap_or(false);
        if used {
            self.google_require_login(account, now, GoogleAccountError::ReauthRequired);
            return;
        }
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.refresh_used = true;
        }
        self.dispatch_google_refresh(account, retry, now);
    }

    fn google_require_login(&mut self, account: &GoogleAccountKey, now: SystemTime, error: GoogleAccountError) {
        let saved = self.vault.google_mark_login_required(account);
        if let Err(vault_error) = &saved {
            self.note(vault_error, now);
        }
        if let Some(rt) = self.google_runtimes.get_mut(account) {
            rt.last_error = Some(error);
            rt.cycling = false;
            rt.queue.clear();
            rt.failed = true;
            rt.refresh_used = false;
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.next_auto = None;
            if saved.is_err() {
                rt.storage_error = Some(StorageFailure::Save);
            }
        }
    }

    fn google_storage_failure(&mut self, account: &GoogleAccountKey, error: VaultError, now: SystemTime) {
        match error {
            VaultError::GoogleStaleTicket => self.google_after_stale(account, now),
            other => {
                if let Some(rt) = self.google_runtimes.get_mut(account) {
                    rt.storage_error = Some(StorageFailure::Save);
                    rt.failed = true;
                }
                self.note(&other, now);
                self.google_abort_cycle(account, now, None);
            }
        }
    }

    fn on_google_list_result(
        &mut self,
        account: GoogleAccountKey,
        generation: u64,
        outcome: Result<Vec<GoogleCalendarEntry>, GoogleCalendarError>,
        now: SystemTime,
    ) {
        {
            let Some(rt) = self.google_runtimes.get_mut(&account) else { return };
            if rt.generation != generation { return; }
            let Some(op) = rt.op.take() else { return };
            if op.generation != generation || !matches!(op.kind, GoogleOpKind::List) {
                return;
            }
            if op.epoch != self.epoch {
                self.google_after_stale(&account, now);
                return;
            }
            rt.last_attempt_at = Some(now);
        }
        match outcome {
            Ok(calendars) => match self.vault.google_install_calendars(&account, calendars) {
                Ok(_) => {
                    if let Some(rt) = self.google_runtimes.get_mut(&account) {
                        rt.last_error = None;
                        rt.storage_error = None;
                    }
                    let queue: Vec<GoogleCalendarId> = self
                        .vault
                        .google_account(&account)
                        .map(|state| {
                            state
                                .calendars
                                .iter()
                                .filter(|calendar| calendar.selected && calendar.can_read_events())
                                .map(|calendar| calendar.id.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(rt) = self.google_runtimes.get_mut(&account) {
                        if rt.cycling {
                            rt.queue = queue.into_iter().collect();
                        } else {
                            rt.queue.clear();
                        }
                    }
                    self.google_advance_queue(&account, now);
                }
                Err(error) => self.google_storage_failure(&account, error, now),
            },
            Err(GoogleCalendarError::Unauthorized) => {
                self.google_unauthorized(&account, GoogleRetry::List, now);
            }
            Err(GoogleCalendarError::ClientBinding) => {
                // The loaded OAuth client does not match the token binding (or
                // there is no client config): no request was sent; sign in again.
                self.google_require_login(&account, now, GoogleAccountError::ReauthRequired);
            }
            Err(error) => {
                let hint = google_rate_limit_hint(&error);
                if let Some(rt) = self.google_runtimes.get_mut(&account) {
                    rt.last_error = Some(GoogleAccountError::Calendar(error.clone()));
                    rt.failed = true;
                }
                match hint {
                    Some(hint) => {
                        let deadline = self.google_bump_backoff(&account, now, hint);
                        self.google_abort_cycle(&account, now, Some(deadline));
                    }
                    None => self.google_abort_cycle(&account, now, None),
                }
            }
        }
    }

    fn on_google_events_result(
        &mut self,
        ticket: GoogleCalendarRefreshTicket,
        generation: u64,
        outcome: Result<Vec<GoogleDatedInstance>, GoogleCalendarError>,
        now: SystemTime,
    ) {
        let account = ticket.account().clone();
        let calendar_id = ticket.calendar_id().clone();
        {
            let Some(rt) = self.google_runtimes.get_mut(&account) else { return };
            if rt.generation != generation { return; }
            let Some(op) = rt.op.take() else { return };
            if op.generation != generation { return; }
            if !matches!(&op.kind, GoogleOpKind::Events(id) if *id == calendar_id) {
                return;
            }
            if op.epoch != self.epoch {
                self.google_after_stale(&account, now);
                return;
            }
            rt.last_attempt_at = Some(now);
            rt.calendar_attempts.insert(calendar_id.clone(), now);
        }
        if matches!(outcome, Err(GoogleCalendarError::Unauthorized)) {
            // Consume the ticket first: a ticket invalidated by a deselect (or
            // any other invalidation) answers StaleTicket, and a late 401 for
            // it must not start a refresh or require a new sign-in.
            match self
                .vault
                .complete_google_calendar_refresh(ticket, outcome, now)
            {
                Ok(_) => {
                    self.google_unauthorized(&account, GoogleRetry::Events(calendar_id), now)
                }
                Err(VaultError::GoogleStaleTicket) => self.google_after_stale(&account, now),
                Err(other) => {
                    if let Some(rt) = self.google_runtimes.get_mut(&account) {
                        rt.storage_error = Some(StorageFailure::Save);
                        rt.failed = true;
                    }
                    self.note(&other, now);
                    self.google_abort_cycle(&account, now, None);
                }
            }
            return;
        }
        if matches!(outcome, Err(GoogleCalendarError::ClientBinding)) {
            // No events request was sent for a mismatched client binding.
            let _ = self
                .vault
                .complete_google_calendar_refresh(ticket, outcome, now);
            self.google_require_login(&account, now, GoogleAccountError::ReauthRequired);
            return;
        }
        let hint = outcome.as_ref().err().and_then(google_rate_limit_hint);
        let error_for_record = outcome.as_ref().err().cloned();
        match self.vault.complete_google_calendar_refresh(ticket, outcome, now) {
            Ok(GoogleCalendarCompletion::Stored { .. }) => {
                if let Some(rt) = self.google_runtimes.get_mut(&account) {
                    rt.calendar_errors.remove(&calendar_id);
                    rt.last_error = None;
                    rt.storage_error = None;
                }
                self.google_advance_queue(&account, now);
            }
            Ok(GoogleCalendarCompletion::Failed { error }) => {
                if let Some(rt) = self.google_runtimes.get_mut(&account) {
                    rt.calendar_errors.insert(calendar_id.clone(), error.clone());
                    rt.failed = true;
                }
                match hint {
                    Some(hint) => {
                        let deadline = self.google_bump_backoff(&account, now, hint);
                        self.google_abort_cycle(&account, now, Some(deadline));
                    }
                    None => self.google_advance_queue(&account, now),
                }
            }
            Err(VaultError::GoogleStaleTicket) => self.google_after_stale(&account, now),
            Err(other) => {
                if let Some(rt) = self.google_runtimes.get_mut(&account) {
                    rt.storage_error = Some(StorageFailure::Save);
                    rt.failed = true;
                    if let Some(error) = error_for_record {
                        rt.calendar_errors.insert(calendar_id.clone(), error);
                    }
                }
                self.note(&other, now);
                self.google_abort_cycle(&account, now, None);
            }
        }
    }

    fn on_google_refresh_result(
        &mut self,
        ticket: GoogleTokenRefreshTicket,
        generation: u64,
        outcome: Result<GoogleBoundTokens, GoogleLoginError>,
        now: SystemTime,
    ) {
        let account = ticket.account().clone();
        let retry = {
            let Some(rt) = self.google_runtimes.get_mut(&account) else { return };
            if rt.generation != generation { return; }
            let Some(op) = rt.op.take() else { return };
            if op.generation != generation { return; }
            let GoogleOpKind::Refresh(retry) = op.kind else { return };
            if op.epoch != self.epoch {
                self.google_after_stale(&account, now);
                return;
            }
            rt.last_attempt_at = Some(now);
            retry
        };
        match outcome {
            Ok(tokens) => {
                match self.vault.complete_google_token_refresh(
                    ticket,
                    GoogleTokenRefreshOutcome::Refreshed(tokens),
                ) {
                    Ok(()) => {
                        if let Some(rt) = self.google_runtimes.get_mut(&account) {
                            rt.last_error = None;
                            rt.storage_error = None;
                        }
                        match retry {
                            GoogleRetry::List => self.dispatch_google_list(&account, now),
                            GoogleRetry::Events(calendar_id) => {
                                self.dispatch_google_events(&account, calendar_id, now)
                            }
                        }
                    }
                    Err(VaultError::GoogleStaleTicket) => self.google_after_stale(&account, now),
                    Err(other) => {
                        // The RotationPending marker is already durable: the old
                        // token stays blocked until a new interactive sign-in.
                        if let Some(rt) = self.google_runtimes.get_mut(&account) {
                            rt.last_error = Some(GoogleAccountError::RefreshResultLost);
                            rt.storage_error = Some(StorageFailure::Save);
                        }
                        self.note(&other, now);
                        self.google_stop(&account);
                    }
                }
            }
            Err(error) => match error.refresh_failure() {
                crate::google::GoogleRefreshFailure::Temporary => {
                    // A 429/5xx token-endpoint answer may carry Retry-After;
                    // it is honoured exactly like a Calendar quota hint.
                    let hint = error.retry_after();
                    let deadline = self.google_bump_backoff(&account, now, hint);
                    let completed = self.vault.complete_google_token_refresh(
                        ticket,
                        GoogleTokenRefreshOutcome::TemporaryFailure,
                    );
                    match completed {
                        Ok(()) => {
                            if let Some(rt) = self.google_runtimes.get_mut(&account) {
                                rt.last_error = Some(GoogleAccountError::RefreshTemporary);
                                rt.storage_error = None;
                            }
                        }
                        Err(VaultError::GoogleStaleTicket) => {
                            self.google_after_stale(&account, now);
                            return;
                        }
                        Err(other) => {
                            if let Some(rt) = self.google_runtimes.get_mut(&account) {
                                rt.last_error = Some(GoogleAccountError::RefreshTemporary);
                                rt.storage_error = Some(StorageFailure::Save);
                            }
                            self.note(&other, now);
                        }
                    }
                    if let Some(rt) = self.google_runtimes.get_mut(&account) {
                        rt.failed = true;
                    }
                    self.google_abort_cycle(&account, now, Some(deadline));
                }
                crate::google::GoogleRefreshFailure::ReauthRequired => {
                    let saved = self.vault.complete_google_token_refresh(
                        ticket,
                        GoogleTokenRefreshOutcome::ReauthRequired,
                    );
                    if let Some(rt) = self.google_runtimes.get_mut(&account) {
                        rt.last_error = Some(GoogleAccountError::ReauthRequired);
                        if saved.is_err() {
                            rt.storage_error = Some(StorageFailure::Save);
                        }
                    }
                    self.google_stop(&account);
                }
                crate::google::GoogleRefreshFailure::ResultLost => {
                    let _ = self.vault.complete_google_token_refresh(
                        ticket,
                        GoogleTokenRefreshOutcome::ResultLost,
                    );
                    if let Some(rt) = self.google_runtimes.get_mut(&account) {
                        rt.last_error = Some(GoogleAccountError::RefreshResultLost);
                    }
                    self.google_stop(&account);
                }
            },
        }
    }

    // ---- network dispatch -----------------------------------------------

    fn dispatch_discovery(&mut self, id: ProfileId, now: SystemTime) {
        let ticket = match self.vault.begin_discovery(id, now) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.begin_failed(id, error, now);
                return;
            }
        };
        let client = match self.vault.store().client(id) {
            Ok(client) => client,
            Err(error) => {
                // No client: cannot send. Abort the cycle and record the cause.
                self.abort_cycle(id, now, None);
                if let Some(rt) = self.runtimes.get_mut(&id) {
                    rt.last_error = Some(match error {
                        StoreError::Unauthorized => CalendarError::Unauthorized,
                        _ => CalendarError::Transport(TransportError::Other),
                    });
                }
                return;
            }
        };
        let epoch = self.epoch;
        if let Some(rt) = self.runtimes.get_mut(&id) {
            rt.op = Some(InFlight { epoch, href: None });
            rt.last_attempt_at = Some(now);
        }
        let sender = self.sender.clone();
        let spawned = thread::Builder::new()
            .name("w-clock-calendar-discover".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| client.discover()))
                    .unwrap_or(Err(CalendarError::Transport(TransportError::Other)));
                let _ = sender.send(Event::Result(WorkResult {
                    epoch,
                    kind: WorkKind::Discovery { ticket, outcome },
                }));
            });
        if spawned.is_err() {
            self.spawn_failed(id, now);
        }
    }

    fn dispatch_refresh(&mut self, id: ProfileId, href: Url, now: SystemTime) {
        let Some(zone) = self.zone.clone() else {
            self.abort_cycle(id, now, None);
            return;
        };
        let week = *zone.calendar_week();
        let ticket = match self.vault.begin_refresh(id, &href, &week, now) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.begin_failed(id, error, now);
                return;
            }
        };
        let client: YandexDav = match self.vault.store().client(id) {
            Ok(client) => client,
            Err(error) => {
                self.abort_cycle(id, now, None);
                if let Some(rt) = self.runtimes.get_mut(&id) {
                    rt.last_error = Some(match error {
                        StoreError::Unauthorized => CalendarError::Unauthorized,
                        _ => CalendarError::Transport(TransportError::Other),
                    });
                }
                return;
            }
        };
        let epoch = self.epoch;
        if let Some(rt) = self.runtimes.get_mut(&id) {
            rt.op = Some(InFlight {
                epoch,
                href: Some(href.as_str().to_owned()),
            });
            rt.last_attempt_at = Some(now);
            rt.collections
                .entry(href.as_str().to_owned())
                .or_default()
                .last_attempt_at = Some(now);
        }
        let sender = self.sender.clone();
        let query_href = href.clone();
        let spawned = thread::Builder::new()
            .name("w-clock-calendar-refresh".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    client.calendar_query(&query_href, &week)
                }))
                .unwrap_or(Err(CalendarError::Transport(TransportError::Other)));
                let _ = sender.send(Event::Result(WorkResult {
                    epoch,
                    kind: WorkKind::Refresh { ticket, outcome },
                }));
            });
        if spawned.is_err() {
            self.spawn_failed(id, now);
        }
    }

    fn spawn_failed(&mut self, id: ProfileId, now: SystemTime) {
        if let Some(rt) = self.runtimes.get_mut(&id) {
            rt.op = None;
            rt.storage_error = Some(StorageFailure::Begin);
        }
        self.abort_cycle(id, now, None);
    }

    /// The mark could not be written or the store refused the begin: there is
    /// no ticket, so nothing is sent. Schedule the next attempt and return.
    fn begin_failed(&mut self, id: ProfileId, error: VaultError, now: SystemTime) {
        match &error {
            VaultError::Store(StoreError::Unauthorized) => {
                if let Some(rt) = self.runtimes.get_mut(&id) {
                    rt.cycle = None;
                    rt.next_auto = None;
                    rt.pending_manual = false;
                    rt.manual_due = false;
                    // The backoff level and deadline survive a 401 too: only a
                    // fully successful cycle may reset them.
                }
            }
            VaultError::Store(StoreError::RateLimited { retry_after, .. }) => {
                let deadline = self.bump_backoff(id, now, *retry_after);
                self.abort_cycle(id, now, Some(deadline));
            }
            VaultError::Store(StoreError::StaleTicket) => {
                self.abort_cycle(id, now, Some(now));
            }
            VaultError::Store(_) => {
                self.abort_cycle(id, now, None);
            }
            _ => {
                if let Some(rt) = self.runtimes.get_mut(&id) {
                    rt.storage_error = Some(StorageFailure::Begin);
                }
                self.note(&error, now);
                self.abort_cycle(id, now, None);
            }
        }
    }

    fn bump_backoff(&mut self, id: ProfileId, now: SystemTime, hint: Option<RetryAfter>) -> SystemTime {
        let level = self
            .runtimes
            .get(&id)
            .map(|rt| rt.backoff_level.saturating_add(1))
            .unwrap_or(1);
        let deadline = rate_limit_deadline(level, now, hint);
        if let Some(rt) = self.runtimes.get_mut(&id) {
            rt.backoff_level = level;
            rt.backoff_until = Some(match rt.backoff_until {
                Some(old) if old > deadline => old,
                _ => deadline,
            });
        }
        deadline
    }

    fn abort_cycle(&mut self, id: ProfileId, now: SystemTime, retry_at: Option<SystemTime>) {
        let paused = self.paused(id);
        let interval = self.interval(id);
        if let Some(rt) = self.runtimes.get_mut(&id) {
            rt.cycle = None;
            rt.manual_due = false;
            rt.pending_manual = false;
            rt.recovering = false;
            rt.next_auto = match retry_at {
                Some(time) => Some(time),
                None => {
                    if paused {
                        None
                    } else {
                        Some(add_duration(now, interval))
                    }
                }
            };
        }
    }

    // ---- results --------------------------------------------------------

    fn handle_result(&mut self, result: WorkResult, now: SystemTime) {
        let epoch = result.epoch;
        match result.kind {
            WorkKind::GoogleList { account, generation, outcome } => {
                self.on_google_list_result(account, generation, outcome, now);
            }
            WorkKind::GoogleEvents { ticket, generation, outcome } => {
                self.on_google_events_result(ticket, generation, outcome, now);
            }
            WorkKind::GoogleRefresh { ticket, generation, outcome } => {
                self.on_google_refresh_result(ticket, generation, outcome, now);
            }
            WorkKind::GoogleLogin { attempt, outcome } => {
                self.on_google_login_result(attempt, outcome, now);
            }
            WorkKind::Refresh { ticket, outcome } => {
                let id = ticket.profile();
                let href = ticket.href().clone();
                let Some(rt) = self.runtimes.get_mut(&id) else { return };
                if rt.op.as_ref().map(|op| op.epoch) != Some(epoch) {
                    return;
                }
                rt.op = None;
                if epoch != self.epoch {
                    // A new week or zone version was applied while the request
                    // was in flight. The ticket was invalidated; the answer is
                    // discarded without touching the store.
                    return;
                }
                let outcome_error = outcome.as_ref().err().cloned();
                match self.vault.complete(ticket, outcome, now) {
                    Ok(RefreshCompletion::Stored { .. }) => {
                        if let Some(rt) = self.runtimes.get_mut(&id) {
                            rt.storage_error = None;
                            rt.collections
                                .entry(href.as_str().to_owned())
                                .or_default()
                                .last_success_at = Some(now);
                        }
                        self.advance_cycle(id, now);
                    }
                    Ok(RefreshCompletion::Failed { error }) => {
                        self.after_refresh_failure(id, &href, &error, now, true);
                    }
                    Err(VaultError::Store(StoreError::StaleTicket)) => {
                        self.after_stale(id, now);
                    }
                    Err(_error) => {
                        if let Some(rt) = self.runtimes.get_mut(&id) {
                            rt.storage_error = Some(StorageFailure::Save);
                        }
                        match &outcome_error {
                            Some(error) => {
                                self.after_refresh_failure(id, &href, error, now, false);
                            }
                            None => {
                                // A success that could not be saved is not a success.
                                // Schedule a normal retry (never a tight loop).
                                self.abort_cycle(id, now, None);
                            }
                        }
                    }
                }
            }
            WorkKind::Discovery { ticket, outcome } => {
                let id = ticket.profile();
                let Some(rt) = self.runtimes.get_mut(&id) else { return };
                if rt.op.as_ref().map(|op| op.epoch) != Some(epoch) {
                    return;
                }
                rt.op = None;
                if epoch != self.epoch {
                    return;
                }
                let outcome_error = outcome.as_ref().err().cloned();
                match self.vault.complete_discovery(ticket, outcome, now) {
                    Ok(DiscoveryCompletion::Installed { .. }) => {
                        if let Some(rt) = self.runtimes.get_mut(&id) {
                            rt.last_error = None;
                            rt.storage_error = None;
                        }
                        let remaining: VecDeque<Url> = self
                            .vault
                            .store()
                            .calendars(id)
                            .map(|list| {
                                list.into_iter()
                                    .filter(|calendar| calendar.selected)
                                    .map(|calendar| calendar.href)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let has_more = !remaining.is_empty();
                        if let Some(rt) = self.runtimes.get_mut(&id) {
                            if let Some(cycle) = rt.cycle.as_mut() {
                                cycle.stage = Stage::Refresh(remaining);
                            }
                        }
                        if has_more {
                            self.advance_cycle(id, now);
                        } else {
                            self.finish_cycle(id, now);
                        }
                    }
                    Ok(DiscoveryCompletion::Failed { error }) => {
                        match &error {
                            CalendarError::Unauthorized => {
                                self.stop_after_unauthorized(id);
                            }
                            CalendarError::RateLimited { retry_after, .. } => {
                                let deadline = self.bump_backoff(id, now, *retry_after);
                                self.abort_cycle(id, now, Some(deadline));
                            }
                            _ => {
                                if let Some(rt) = self.runtimes.get_mut(&id) {
                                    rt.last_error = Some(error);
                                }
                                self.abort_cycle(id, now, None);
                            }
                        }
                    }
                    Err(VaultError::Store(StoreError::StaleTicket)) => {
                        self.after_stale(id, now);
                    }
                    Err(_error) => {
                        if let Some(rt) = self.runtimes.get_mut(&id) {
                            rt.storage_error = Some(StorageFailure::Save);
                        }
                        match &outcome_error {
                            Some(CalendarError::Unauthorized) => {
                                self.stop_after_unauthorized(id);
                            }
                            Some(CalendarError::RateLimited { retry_after, .. }) => {
                                let deadline = self.bump_backoff(id, now, *retry_after);
                                self.abort_cycle(id, now, Some(deadline));
                            }
                            Some(error) => {
                                if let Some(rt) = self.runtimes.get_mut(&id) {
                                    rt.last_error = Some(error.clone());
                                }
                                self.abort_cycle(id, now, None);
                            }
                            None => self.abort_cycle(id, now, None),
                        }
                    }
                }
            }
        }
    }

    fn after_refresh_failure(
        &mut self,
        id: ProfileId,
        href: &Url,
        error: &CalendarError,
        now: SystemTime,
        saved: bool,
    ) {
        match error {
            CalendarError::Unauthorized => self.stop_after_unauthorized(id),
            CalendarError::RateLimited { retry_after, .. } => {
                let deadline = self.bump_backoff(id, now, *retry_after);
                self.abort_cycle(id, now, Some(deadline));
            }
            CalendarError::Forbidden => {
                if !saved {
                    self.abort_cycle(id, now, None);
                } else {
                    if let Some(rt) = self.runtimes.get_mut(&id) {
                        if let Some(cycle) = rt.cycle.as_mut() {
                            cycle.failed = true;
                        }
                    }
                    let _ = href;
                    self.advance_cycle(id, now);
                }
            }
            _ => {
                if !saved {
                    self.abort_cycle(id, now, None);
                } else {
                    if let Some(rt) = self.runtimes.get_mut(&id) {
                        if let Some(cycle) = rt.cycle.as_mut() {
                            cycle.failed = true;
                        }
                    }
                    self.advance_cycle(id, now);
                }
            }
        }
    }

    fn stop_after_unauthorized(&mut self, id: ProfileId) {
        if let Some(rt) = self.runtimes.get_mut(&id) {
            rt.last_error = Some(CalendarError::Unauthorized);
            rt.cycle = None;
            rt.next_auto = None;
            rt.pending_manual = false;
            rt.manual_due = false;
            rt.recovering = false;
            // Do not reset backoff_level / backoff_until here: the limit
            // history and its deadline survive until a fully successful cycle.
        }
    }

    /// The current step was invalidated (stale ticket or a local invalidation).
    /// Never hang: drop the cycle, keep the profile idle and due now so the
    /// new generation can start as soon as possible.
    fn after_stale(&mut self, id: ProfileId, now: SystemTime) {
        let authorized = self.vault.store().is_authorized(id).unwrap_or(false);
        let paused = self.paused(id);
        let zone_ok = self.zone.is_some();
        if let Some(rt) = self.runtimes.get_mut(&id) {
            // A manual refresh queued while a cycle was active, and the
            // explicit login/re-login that made the ticket stale, both mean
            // "run the new generation now" — including while paused.
            let manual = rt.pending_manual || rt.manual_due;
            rt.cycle = None;
            rt.recovering = false;
            rt.pending_manual = false;
            rt.manual_due = manual && authorized && zone_ok;
            rt.next_auto = if authorized && zone_ok && (!paused || manual) {
                Some(now)
            } else {
                None
            };
        }
    }

    /// Continue with the next selected collection, or finish the cycle.
    fn advance_cycle(&mut self, id: ProfileId, now: SystemTime) {
        let next = match self.runtimes.get_mut(&id) {
            Some(rt) => match rt.cycle.as_mut() {
                Some(cycle) => match &mut cycle.stage {
                    Stage::Refresh(remaining) => remaining.pop_front(),
                    Stage::Discovery => None,
                },
                None => return,
            },
            None => return,
        };
        match next {
            Some(href) => self.dispatch_refresh(id, href, now),
            None => self.finish_cycle(id, now),
        }
    }

    fn finish_cycle(&mut self, id: ProfileId, now: SystemTime) {
        let paused = self.paused(id);
        let interval = self.interval(id);
        let pending_manual = self
            .runtimes
            .get(&id)
            .map(|rt| rt.pending_manual)
            .unwrap_or(false);
        let authorized = self.vault.store().is_authorized(id).unwrap_or(false);
        let zone_ok = self.zone.is_some();
        if let Some(rt) = self.runtimes.get_mut(&id) {
            let success = rt.cycle.as_ref().map(|cycle| !cycle.failed).unwrap_or(false);
            if success {
                rt.backoff_level = 0;
                rt.backoff_until = None;
                rt.last_error = None;
            }
            rt.cycle = None;
            rt.recovering = false;
            rt.pending_manual = false;
            rt.manual_due = false;
            if !authorized || !zone_ok {
                rt.next_auto = None;
            } else if success {
                rt.next_auto = if paused {
                    None
                } else {
                    Some(add_duration(now, interval))
                };
            } else {
                let gate = rt.backoff_until.filter(|gate| *gate > now);
                rt.next_auto = match gate {
                    Some(gate) => Some(gate),
                    None => {
                        if paused {
                            None
                        } else {
                            Some(add_duration(now, interval))
                        }
                    }
                };
            }
            if pending_manual && authorized && zone_ok {
                // One more coalesced manual cycle right after this one; the
                // gates are still checked by tick_profile.
                rt.manual_due = true;
                rt.next_auto = Some(now);
            }
        }
    }

    // ---- view -----------------------------------------------------------

    fn build_view(&self, now: SystemTime) -> CalendarView {
        let mut profiles = Vec::new();
        let mut keys = self.vault.profile_keys();
        for key in self.vault.pending_deletions() {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        for key in keys {
            let Some(settings) = self.vault.settings(&key) else { continue };
            let id = if settings.deleting {
                None
            } else {
                self.vault.profile_id(&key)
            };
            let rt = id.and_then(|id| self.runtimes.get(&id));
            let authorized = id
                .map(|id| self.vault.store().is_authorized(id).unwrap_or(false))
                .unwrap_or(false);
            let principal = id.and_then(|id| {
                self.vault
                    .store()
                    .profile_principal(id)
                    .ok()
                    .flatten()
                    .cloned()
            });
            let mut collections = Vec::new();
            if let Some(id) = id {
                // After a 401 the account is hidden but the per-collection
                // statuses must stay: the list is still available, while
                // snapshot() returns None for the hidden account.
                if let Ok(list) = self.vault.store().calendars_for_view(id) {
                    for calendar in list {
                            let href_text = calendar.href.as_str().to_owned();
                            let in_flight_this = rt
                                .and_then(|rt| rt.op.as_ref())
                                .and_then(|op| op.href.as_deref())
                                == Some(href_text.as_str());
                            let collection_rt = rt.and_then(|rt| rt.collections.get(&href_text));
                            let snapshot = self
                                .zone
                                .as_ref()
                                .and_then(|zone| {
                                    self.vault
                                        .store()
                                        .snapshot(id, &calendar.href, zone.calendar_week())
                                })
                                .map(|stored| SnapshotView {
                                    fetched_at: stored.fetched_at(),
                                    events: Arc::from(stored.events().to_vec()),
                                });
                            let snapshot_time = snapshot.as_ref().map(|value| value.fetched_at);
                            let runtime_success =
                                collection_rt.and_then(|value| value.last_success_at);
                            let last_success_at = match (snapshot_time, runtime_success) {
                                (Some(a), Some(b)) => Some(a.max(b)),
                                (a, b) => a.or(b),
                            };
                            let last_success_age = last_success_at
                                .and_then(|at| now.duration_since(at).ok());
                            let error = calendar.last_error.clone();
                            let status = if !authorized {
                                CollectionStatus::Unauthorized
                            } else if calendar.forbidden {
                                CollectionStatus::Forbidden
                            } else if !calendar.selected {
                                CollectionStatus::NotSelected
                            } else if in_flight_this {
                                CollectionStatus::InFlight
                            } else if settings.paused {
                                CollectionStatus::Paused
                            } else if error.is_some() {
                                CollectionStatus::Failed
                            } else if snapshot.is_some() {
                                CollectionStatus::Ready
                            } else {
                                CollectionStatus::Waiting
                            };
                            let next_attempt_at = if calendar.selected
                                && authorized
                                && !settings.paused
                                && !in_flight_this
                            {
                                rt.and_then(|value| value.next_auto)
                            } else {
                                None
                            };
                            collections.push(CollectionView {
                                href: calendar.href,
                                display_name: calendar.display_name,
                                selected: calendar.selected,
                                visible: calendar.visible,
                                forbidden: calendar.forbidden,
                                status,
                                last_attempt_at: collection_rt
                                    .and_then(|value| value.last_attempt_at),
                                last_success_at,
                                last_success_age,
                                error,
                                next_attempt_at,
                                snapshot,
                            });
                        }
                    }
            }
            let gate = rt.and_then(|rt| rt.backoff_until);
            let store_gate = id.and_then(|id| self.vault.store().retry_until(id));
            let retry_after_until = match (gate, store_gate) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            }
            .filter(|until| *until > now);
            profiles.push(ProfileView {
                profile: id,
                key,
                principal,
                paused: settings.paused,
                interval_minutes: settings.interval_minutes,
                deleting: settings.deleting,
                authorized,
                recovering: rt.map(|rt| rt.recovering).unwrap_or(false),
                in_flight: rt.map(|rt| rt.op.is_some()).unwrap_or(false),
                next_refresh_at: rt.and_then(|rt| rt.next_auto),
                retry_after_until,
                last_attempt_at: rt.and_then(|rt| rt.last_attempt_at),
                last_error: rt.and_then(|rt| rt.last_error.clone()),
                storage_error: rt.and_then(|rt| rt.storage_error),
                collections,
            });
        }
        // Bind styles only to the live identity of this exact view. A record
        // saved for a previous principal or a vanished href never matches.
        let records = self.vault.style_records();
        let mut styles = Vec::new();
        for profile in &profiles {
            if profile.profile.is_none() {
                continue;
            }
            let Some(principal) = profile.principal.as_ref() else {
                continue;
            };
            for collection in &profile.collections {
                let Some(record) = records.iter().find(|record| {
                    record.provider == profile.key.provider()
                        && record.login == profile.key.login()
                        && record.principal == principal.as_str()
                        && record.href == collection.href.as_str()
                }) else {
                    continue;
                };
                let Ok(stable) = YandexCollectionKey::new(
                    profile.key.clone(),
                    principal.clone(),
                    collection.href.clone(),
                ) else {
                    continue;
                };
                styles.push(CalendarStyleView {
                    key: CalendarCollectionKey::Yandex(stable),
                    style: record.style(),
                });
            }
        }
        let google_accounts = self.build_google_accounts(now);
        for account in &google_accounts {
            for calendar in &account.calendars {
                let key = GoogleCalendarKey::new(
                    account.account.clone(),
                    calendar.calendar_id.clone(),
                );
                if let Some(style) = self.vault.google_style(&key) {
                    styles.push(CalendarStyleView {
                        key: CalendarCollectionKey::Google(key),
                        style,
                    });
                }
            }
        }
        CalendarView {
            version: self.version,
            sampled_at: now,
            zone: self.zone.clone(),
            appearance: self.vault.appearance(),
            styles,
            appearance_receipt: self.appearance_receipt.clone(),
            profiles,
            google_accounts,
            notice: self.notice.clone(),
        }
    }

    /// The Google part of the immutable view: only data that still belongs to
    /// the verified week and is still authorized is published. A deleting
    /// account exposes no calendars; revoked snapshots were already cleared.
    fn build_google_accounts(&self, now: SystemTime) -> Vec<GoogleAccountView> {
        let mut out = Vec::new();
        let week = self.zone.as_ref().map(|zone| *zone.calendar_week());
        for state in self.vault.google_accounts() {
            let account = state.account.clone();
            let rt = self.google_runtimes.get(&account);
            let mut calendars = Vec::new();
            if !state.deleting {
                for calendar in &state.calendars {
                    let snapshot = week.and_then(|week| state.snapshot(&calendar.id, &week));
                    let (week_field, instances) = match snapshot {
                        Some(snapshot) => (
                            Some(snapshot.week),
                            Arc::from(snapshot.instances.clone()),
                        ),
                        None => (None, Arc::from(Vec::new())),
                    };
                    let calendar_error = rt
                        .and_then(|rt| rt.calendar_errors.get(&calendar.id).cloned());
                    let account_error = rt.and_then(|rt| rt.last_error.as_ref());
                    let in_flight_this = rt.is_some_and(|rt| match &rt.op {
                        Some(op) => match &op.kind {
                            GoogleOpKind::Events(id) => id == &calendar.id,
                            _ => false,
                        },
                        None => false,
                    });
                    let list_in_flight = rt.is_some_and(|rt| {
                        matches!(&rt.op, Some(op) if matches!(op.kind, GoogleOpKind::List))
                    });
                    let rotation_pending = state.auth_state == GoogleAuthState::RotationPending;
                    let refresh_in_flight = rotation_pending
                        && rt.is_some_and(|rt| rt.op.is_some());
                    let status = if state.auth_state == GoogleAuthState::LoginRequired {
                        CollectionStatus::Unauthorized
                    } else if !calendar.selected {
                        CollectionStatus::NotSelected
                    } else if calendar.deleted || !calendar.can_read_events() {
                        CollectionStatus::Forbidden
                    } else if in_flight_this || list_in_flight || refresh_in_flight {
                        CollectionStatus::InFlight
                    } else if rotation_pending {
                        // A pending rotation with no request in flight is the
                        // lost-result case: the old token is blocked, but the
                        // already accepted snapshot copy is still a valid view.
                        CollectionStatus::Failed
                    } else if state.paused {
                        CollectionStatus::Paused
                    } else if calendar_error.is_some() || account_error.is_some() {
                        CollectionStatus::Failed
                    } else if snapshot.is_some() {
                        CollectionStatus::Ready
                    } else {
                        CollectionStatus::Waiting
                    };
                    let last_success_at = snapshot.map(|snapshot| snapshot.fetched_at);
                    let last_success_age = last_success_at.and_then(|at| now.duration_since(at).ok());
                    let next_attempt_at = if calendar.selected
                        && calendar.can_read_events()
                        && state.auth_state == GoogleAuthState::Active
                        && !state.paused
                        && !in_flight_this
                        && !list_in_flight
                    {
                        rt.and_then(|rt| rt.next_auto)
                    } else {
                        None
                    };
                    calendars.push(GoogleCalendarView {
                        calendar_id: calendar.id.clone(),
                        display_name: calendar.display_name.clone(),
                        primary: calendar.primary,
                        selected: calendar.selected,
                        visible: calendar.visible,
                        week: week_field,
                        instances,
                        status,
                        last_attempt_at: rt
                            .and_then(|rt| rt.calendar_attempts.get(&calendar.id).copied()),
                        last_success_at,
                        last_success_age,
                        error: calendar_error,
                        next_attempt_at,
                    });
                }
            }
            let last_full_success = state.last_full_success;
            let last_full_success_age = last_full_success.and_then(|at| now.duration_since(at).ok());
            out.push(GoogleAccountView {
                account,
                session: SessionGeneration::new(rt.map(|rt| rt.generation).unwrap_or(0)),
                calendars,
                auth_state: state.auth_state,
                paused: state.paused,
                interval_minutes: state.interval_minutes,
                deleting: state.deleting,
                in_flight: rt.is_some_and(|rt| rt.op.is_some()),
                last_attempt_at: rt.and_then(|rt| rt.last_attempt_at),
                last_full_success,
                last_full_success_age,
                next_refresh_at: rt.and_then(|rt| rt.next_auto),
                retry_after_until: rt
                    .and_then(|rt| rt.backoff_until)
                    .filter(|until| *until > now),
                error: rt.and_then(|rt| rt.last_error.clone()),
                storage_error: rt.and_then(|rt| rt.storage_error),
            });
        }
        out
    }
}



#[cfg(test)]
mod google_login_control_tests {
    use super::*;

    fn control() -> (GoogleLoginControl, Receiver<Event>) {
        let (sender, receiver) = sync_channel(16);
        (GoogleLoginControl::new(sender), receiver)
    }

    fn key() -> GoogleAccountKey {
        GoogleAccountKey::new(GoogleSub::new("control-sub").unwrap())
    }

    /// Sequence 1: the owner saw a live attempt, then a synchronous cancel won
    /// the race before the atomic active -> committing transition. The cancel
    /// receipt must never be overwritten by a success (or an error).
    #[test]
    fn google_login_control_cancel_before_commit_is_never_overwritten() {
        let (control, _events) = control();
        let (attempt, _flag) = control.begin(None).unwrap();
        assert!(control.mark_accepted(attempt));
        let seen = control.active(attempt).expect("live attempt");
        assert!(!seen.cancel.is_cancelled());

        // Cancel wins before the committing transition (pre-fix the owner
        // went straight from this check to the vault write).
        assert!(control.cancel_attempt(attempt));
        assert_eq!(
            control.view().outcome,
            Some(Err(GoogleLoginError::Cancelled))
        );
        assert!(!control.begin_commit(attempt));
        // finish of a cancelled attempt is refused for success and for error.
        control.finish(attempt, Ok(key()));
        assert_eq!(
            control.view().outcome,
            Some(Err(GoogleLoginError::Cancelled))
        );
        control.finish(attempt, Err(GoogleLoginError::Storage));
        assert_eq!(
            control.view().outcome,
            Some(Err(GoogleLoginError::Cancelled))
        );
        assert_eq!(control.view().attempt, attempt);
        assert!(!control.view().in_progress);

        // The cancelled attempt released the reservation: a new login is not
        // Busy, and the stale finish of the old attempt cannot touch it.
        let (next, _flag) = control.begin(None).unwrap();
        assert_ne!(next, attempt);
        assert_eq!(control.view().attempt, next);
        assert!(control.view().in_progress);
        control.finish(attempt, Ok(key()));
        assert_eq!(control.view().attempt, next);
        assert!(control.view().in_progress);
        assert_eq!(control.view().outcome, None);
    }

    /// Sequence 2: the owner won and moved the attempt to committing before
    /// the cancel. Cancel is then refused, a second login is Busy, and only
    /// the attempt's own finish publishes the result.
    #[test]
    fn google_login_control_commit_wins_and_refuses_cancel_and_a_second_login() {
        let (control, _events) = control();
        let (attempt, _flag) = control.begin(None).unwrap();
        assert!(control.mark_accepted(attempt));
        assert!(control.begin_commit(attempt));

        // While committing (the caller now does the vault I/O without the
        // mutex) cancel is refused and the view is still in progress.
        assert!(!control.cancel_attempt(attempt));
        assert!(control.view().in_progress);
        assert_eq!(control.view().outcome, None);
        // A second login is refused with Busy and leaves the attempt intact.
        assert_eq!(
            control.begin(None).unwrap_err(),
            GoogleLoginStartError::Busy
        );
        // finish of a foreign attempt does nothing.
        control.finish(attempt + 100, Ok(key()));
        assert_eq!(control.view().attempt, attempt);
        assert_eq!(control.view().outcome, None);
        assert!(control.view().in_progress);

        control.finish(attempt, Ok(key()));
        let view = control.view();
        assert_eq!(view.outcome, Some(Ok(key())));
        assert!(!view.in_progress);
        assert_eq!(view.attempt, attempt);
        // After finish: the old attempt is gone, a new login gets a new id.
        assert!(!control.cancel_attempt(attempt));
        let (next, _flag) = control.begin(None).unwrap();
        assert_ne!(next, attempt);
        assert_eq!(control.view().attempt, next);
    }

    /// A committing attempt that fails in the vault still owns its receipt;
    /// a cancelled attempt's receipt is not overwritten by that error.
    #[test]
    fn google_login_control_commit_error_is_its_own_and_cancelled_error_is_stable() {
        let (control, _events) = control();
        let (attempt, _flag) = control.begin(None).unwrap();
        assert!(control.mark_accepted(attempt));
        assert!(control.begin_commit(attempt));
        assert!(!control.cancel_attempt(attempt));
        control.finish(attempt, Err(GoogleLoginError::Storage));
        assert_eq!(
            control.view().outcome,
            Some(Err(GoogleLoginError::Storage))
        );
        assert!(!control.view().in_progress);

        let (cancelled, _flag) = control.begin(None).unwrap();
        assert!(control.mark_accepted(cancelled));
        assert!(control.cancel_attempt(cancelled));
        assert!(!control.begin_commit(cancelled));
        control.finish(cancelled, Err(GoogleLoginError::Storage));
        assert_eq!(
            control.view().outcome,
            Some(Err(GoogleLoginError::Cancelled))
        );
    }
}
