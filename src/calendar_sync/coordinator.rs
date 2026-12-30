//! Coordinator: the single non-UI owner of the calendar state.
//!
//! T-004. One `CalendarCoordinator` owns the `CalendarVault` (and through it
//! the single `CalendarStore`), a bounded event mailbox for commands and
//! network results, independent network executors (one blocking request at a
//! time per profile) and the immutable last view for the window and the
//! account dialog. No UI code touches the vault, the store or a ticket.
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
//! * shutdown stops the owner loop without waiting for a network call.
//!
//! The view never carries credentials, a client, tickets or ports. All its
//! `Debug` implementations are redacted; only counts, flags, times and safe
//! typed errors are shown.

// START_MODULE_CONTRACT
//   PURPOSE: Single non-UI owner of the calendar vault and store: commands, network executors, account-wide retry rules and the immutable last view for the window and the account dialog.
//   SCOPE: CalendarCoordinator handle (bounded mailbox, at most one operation per profile, independent profiles), ticket-bound worker results applied through CalendarVault, pause/manual refresh, 401/403 handling, zone/week invalidation, 429/503 backoff 1..60 minutes with Retry-After, immutable CalendarView with per-collection status/attempt/success/error/next attempt, shutdown without waiting for the network. No UI, no credentials or client in the view, no schedule storage.
//   DEPENDS: M-CALENDAR, M-CALENDAR-SYNC zone/vault
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarCoordinator - handle: non-blocking commands, view(), version(), tick(), shutdown()/join_owner().
//   CalendarClock / SystemCalendarClock / CoordinatorConfig - injected time source and optional view-version notification.
//   CalendarView / ProfileView / CollectionView / SnapshotView - immutable last view; no credentials, clients or tickets.
//   CollectionStatus / StorageFailure / ViewNotice / CommandRejected - safe status and failure categories.
//   backoff_minutes / rate_limit_deadline - pure account-wide 429/503 delay and Retry-After rule.
// END_MODULE_MAP

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use url::Url;
use w_clock_calendar::{
    CalendarError, CalendarEvent, CalendarQueryResult, Credentials,
    DiscoveryCompletion, DiscoveryTicket, ProfileId, RefreshCompletion, RefreshTicket, RetryAfter,
    StoreError, TransportError, YandexDav, YandexDiscovery,
};

use super::appearance::{
    AppearanceReceipt, AppearanceUpdate, CalendarAppearance, CalendarStyleView,
};
use super::vault::{CalendarVault, ProfileKey, VaultError};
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

/// Construction options of a coordinator.
pub struct CoordinatorConfig {
    /// Time source; `SystemCalendarClock` by default.
    pub clock: Arc<dyn CalendarClock>,
    /// Optional notification about a newly published view version.
    pub notify: Option<ViewNotify>,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemCalendarClock),
            notify: None,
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

    /// All selected, visible, non-forbidden collections with a current-week snapshot.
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
            notice: None,
        })));
        let stopping = Arc::new(AtomicBool::new(false));
        let now = config.clock.now();
        let mut owner = Owner {
            vault,
            clock: config.clock,
            notify: config.notify,
            shared: shared.clone(),
            sender: sender.clone(),
            version: 1,
            epoch: 0,
            zone: None,
            runtimes: BTreeMap::new(),
            notice: None,
            appearance_receipt: None,
            stopping: stopping.clone(),
            dirty: true,
        };
        owner.adopt_existing_profiles(now);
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
    shared: Arc<Mutex<Arc<CalendarView>>>,
    sender: SyncSender<Event>,
    version: u64,
    epoch: u64,
    zone: Option<CalendarZone>,
    runtimes: BTreeMap<ProfileId, Runtime>,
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
        earliest.map(|due| due.duration_since(now).unwrap_or(Duration::ZERO))
    }

    fn tick(&mut self, now: SystemTime) {
        let ids: Vec<ProfileId> = self.runtimes.keys().copied().collect();
        for id in ids {
            self.tick_profile(id, now);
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
        let outcome = match self.vault.set_appearance(update) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.note(&error, now);
                Err(error.to_string())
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
            let (Some(id), Some(principal)) = (profile.profile, profile.principal.as_ref()) else {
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
                styles.push(CalendarStyleView {
                    profile: id,
                    principal: principal.clone(),
                    href: collection.href.clone(),
                    style: record.style(),
                });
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
            notice: self.notice.clone(),
        }
    }
}

