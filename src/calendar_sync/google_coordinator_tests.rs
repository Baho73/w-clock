//! T-005 Google coordinator tests: a scripted GoogleSync fake, a manual clock
//! and a temporary DPAPI vault. No network, real accounts, env or UI.

use super::appearance::CalendarStyle;
use super::coordinator::*;
use super::google_store::GoogleAuthState;
use super::identity::{
    CalendarCollectionKey, CalendarCollectionTarget, CalendarSession, GoogleAccountKey,
    GoogleCalendarId, GoogleCalendarKey, GoogleEventId, GoogleSub, GoogleTokenBinding,
};
use super::vault::{CalendarVault, VAULT_FILE_NAME};
use super::zone::{
    CalendarZone, CalendarZoneCache, WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable,
};
use super::*;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, TimeZone, Utc};
use w_clock::schedule::Date as ScheduleDate;
use w_clock_calendar::{HttpRequest, HttpResponse, Transport, TransportError};

use crate::google::{
    GoogleAccessRole, GoogleBoundTokens, GoogleCalendar, GoogleCalendarError, GoogleHttpError,
    GoogleLoginCancel, GoogleLoginError, GoogleRetryAfter, GoogleTokenSet, GOOGLE_SCOPES,
};

// ---- temp dir, manual clock, view notifications ---------------------------

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(super) struct TestDir {
    pub(super) path: PathBuf,
}

impl TestDir {
    pub(super) fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "w-clock-google-coordinator-{}-{label}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub(super) fn vault_path(&self) -> PathBuf {
        self.path.join(VAULT_FILE_NAME)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(super) struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        panic!("Google coordinator tests must never perform Yandex network I/O")
    }
}

pub(super) fn t0() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn now(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

pub(super) struct ManualClock {
    now: Mutex<SystemTime>,
}

impl ManualClock {
    pub(super) fn new(t: SystemTime) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(t),
        })
    }

    pub(super) fn set(&self, t: SystemTime) {
        *self.now.lock().unwrap() = t;
    }
}

impl CalendarClock for ManualClock {
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap()
    }
}

pub(super) struct Signal {
    state: Mutex<u64>,
    cv: Condvar,
}

impl Signal {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(0),
            cv: Condvar::new(),
        })
    }

    pub(super) fn notify(&self, version: u64) {
        *self.state.lock().unwrap() = version;
        self.cv.notify_all();
    }
}

pub(super) fn wait_for<F>(
    coordinator: &CalendarCoordinator,
    signal: &Signal,
    label: &str,
    predicate: F,
) -> Arc<CalendarView>
where
    F: Fn(&CalendarView) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = coordinator.view();
        if predicate(&view) {
            return view;
        }
        let seen = view.version;
        let guard = signal.state.lock().unwrap();
        if *guard <= seen {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                panic!("timeout waiting for {label}: {view:?} google={:?}", view.google_accounts);
            }
            let _ = signal
                .cv
                .wait_timeout_while(guard, left, |state| *state <= seen)
                .unwrap();
        }
    }
}

pub(super) fn tick_at(
    coordinator: &CalendarCoordinator,
    signal: &Signal,
    clock: &ManualClock,
    t: SystemTime,
) {
    let before = coordinator.view().version;
    clock.set(t);
    coordinator.tick().unwrap();
    wait_for(coordinator, signal, "tick view", |view| {
        view.version > before && view.sampled_at >= t
    });
}

/// Poll a side effect of the fake (a call already recorded before the fake
/// blocks on a gate). No view predicate can tell a list phase from an events
/// phase, so gates that need a specific request wait for the recorded call.
fn wait_until(label: &str, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if predicate() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timeout waiting for {label}");
        }
        thread::sleep(Duration::from_millis(2));
    }
}

// ---- zone fixtures --------------------------------------------------------

struct MoscowProbe {
    dst_disabled: bool,
}

impl WindowsTimeZoneProbe for MoscowProbe {
    fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> {
        Ok(WindowsZoneKey::new("Russian Standard Time", self.dst_disabled))
    }

    fn offset_minutes_at(&self, _utc_minute: i64) -> Option<i32> {
        Some(180)
    }
}

fn moscow_zone(monday: ScheduleDate, dst_disabled: bool) -> CalendarZone {
    CalendarZoneCache::new()
        .update(&MoscowProbe { dst_disabled }, monday)
        .expect("Moscow week verifies")
}

fn monday_2026_12_28() -> ScheduleDate {
    ScheduleDate::new(2026, 12, 28).unwrap()
}

fn monday_2027_01_04() -> ScheduleDate {
    ScheduleDate::new(2027, 1, 4).unwrap()
}

pub(super) fn current_zone() -> CalendarZone {
    moscow_zone(monday_2026_12_28(), false)
}

pub(super) fn next_week_zone() -> CalendarZone {
    moscow_zone(monday_2027_01_04(), false)
}

// ---- scripted GoogleSync fake ---------------------------------------------

pub(super) struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

#[derive(Clone)]
pub(super) enum Action {
    Default,
    List(Vec<GoogleCalendar>),
    ListErr(GoogleCalendarError),
    Events(Vec<GoogleDatedInstance>),
    EventsErr(GoogleCalendarError),
    Refresh(GoogleBoundTokens),
    RefreshErr(GoogleLoginError),
    Login(GoogleBoundTokens),
    LoginErr(GoogleLoginError),
    Hold(Arc<Gate>, Arc<Action>),
}

fn resolve(action: Action) -> Action {
    match action {
        Action::Hold(gate, inner) => {
            gate.wait();
            resolve((*inner).clone())
        }
        other => other,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Call {
    List(String),
    Events(String, String),
    Refresh(String),
    Login,
    Reauth(String, bool),
}

struct FakeState {
    list: VecDeque<Action>,
    refresh: VecDeque<Action>,
    auth: VecDeque<Action>,
    events: HashMap<String, VecDeque<Action>>,
    calls: Vec<Call>,
    calendars: Vec<GoogleCalendar>,
    default_events: HashMap<String, Vec<GoogleDatedInstance>>,
    refresh_serial: u64,
}

pub(super) struct FakeGoogle {
    state: Mutex<FakeState>,
}

impl FakeGoogle {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                list: VecDeque::new(),
                refresh: VecDeque::new(),
                auth: VecDeque::new(),
                events: HashMap::new(),
                calls: Vec::new(),
                calendars: Vec::new(),
                default_events: HashMap::new(),
                refresh_serial: 0,
            }),
        })
    }

    pub(super) fn push_list(&self, action: Action) {
        self.state.lock().unwrap().list.push_back(action);
    }

    pub(super) fn push_refresh(&self, action: Action) {
        self.state.lock().unwrap().refresh.push_back(action);
    }

    fn push_auth(&self, action: Action) {
        self.state.lock().unwrap().auth.push_back(action);
    }

    pub(super) fn push_events(&self, calendar: &str, action: Action) {
        self.state
            .lock()
            .unwrap()
            .events
            .entry(calendar.to_owned())
            .or_default()
            .push_back(action);
    }

    pub(super) fn set_calendars(&self, calendars: Vec<GoogleCalendar>) {
        self.state.lock().unwrap().calendars = calendars;
    }

    pub(super) fn set_events(&self, calendar: &str, events: Vec<GoogleDatedInstance>) {
        self.state
            .lock()
            .unwrap()
            .default_events
            .insert(calendar.to_owned(), events);
    }

    pub(super) fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    pub(super) fn count(&self, predicate: impl Fn(&Call) -> bool) -> usize {
        self.state.lock().unwrap().calls.iter().filter(|c| predicate(c)).count()
    }
}

impl GoogleSync for FakeGoogle {
    fn login(&self, _cancel: &GoogleLoginCancel) -> Result<GoogleBoundTokens, GoogleLoginError> {
        let action = {
            let mut state = self.state.lock().unwrap();
            state.calls.push(Call::Login);
            state
                .auth
                .pop_front()
                .unwrap_or(Action::LoginErr(GoogleLoginError::Cancelled))
        };
        match resolve(action) {
            Action::Login(tokens) => Ok(tokens),
            Action::LoginErr(error) => Err(error),
            _ => panic!("unexpected fake action for login"),
        }
    }

    fn reauthorize(
        &self,
        expected_sub: &GoogleSub,
        previous: Option<&GoogleBoundTokens>,
        _cancel: &GoogleLoginCancel,
    ) -> Result<GoogleBoundTokens, GoogleLoginError> {
        let action = {
            let mut state = self.state.lock().unwrap();
            state
                .calls
                .push(Call::Reauth(expected_sub.as_str().to_owned(), previous.is_some()));
            state
                .auth
                .pop_front()
                .unwrap_or(Action::LoginErr(GoogleLoginError::Cancelled))
        };
        match resolve(action) {
            Action::Login(tokens) => Ok(tokens),
            Action::LoginErr(error) => Err(error),
            _ => panic!("unexpected fake action for reauthorize"),
        }
    }

    fn refresh(
        &self,
        previous: &GoogleBoundTokens,
    ) -> Result<GoogleBoundTokens, GoogleLoginError> {
        let action = {
            let mut state = self.state.lock().unwrap();
            state.calls.push(Call::Refresh(
                previous.tokens().refresh_token().unwrap_or("").to_owned(),
            ));
            state.refresh.pop_front().unwrap_or(Action::Default)
        };
        match resolve(action) {
            Action::Default => {
                let mut state = self.state.lock().unwrap();
                state.refresh_serial += 1;
                let serial = state.refresh_serial;
                let access = format!("access-refreshed-{serial}");
                Ok(rebound(previous, &access, previous.tokens().refresh_token()))
            }
            Action::Refresh(tokens) => Ok(tokens),
            Action::RefreshErr(error) => Err(error),
            _ => panic!("unexpected fake action for refresh"),
        }
    }

    fn list_calendars(
        &self,
        tokens: &GoogleBoundTokens,
    ) -> Result<Vec<GoogleCalendar>, GoogleCalendarError> {
        let access_token = tokens.tokens().access_token();
        let action = {
            let mut state = self.state.lock().unwrap();
            state.calls.push(Call::List(access_token.to_owned()));
            state.list.pop_front().unwrap_or(Action::Default)
        };
        match resolve(action) {
            Action::Default => Ok(self.state.lock().unwrap().calendars.clone()),
            Action::List(calendars) => Ok(calendars),
            Action::ListErr(error) => Err(error),
            _ => panic!("unexpected fake action for list_calendars"),
        }
    }

    fn list_events(
        &self,
        tokens: &GoogleBoundTokens,
        calendar_id: &GoogleCalendarId,
        _week: w_clock_calendar::CalendarWeek,
    ) -> Result<Vec<GoogleDatedInstance>, GoogleCalendarError> {
        let access_token = tokens.tokens().access_token();
        let action = {
            let mut state = self.state.lock().unwrap();
            state.calls.push(Call::Events(
                access_token.to_owned(),
                calendar_id.as_str().to_owned(),
            ));
            state
                .events
                .entry(calendar_id.as_str().to_owned())
                .or_default()
                .pop_front()
                .unwrap_or(Action::Default)
        };
        match resolve(action) {
            Action::Default => Ok(self
                .state
                .lock()
                .unwrap()
                .default_events
                .get(calendar_id.as_str())
                .cloned()
                .unwrap_or_default()),
            Action::Events(events) => Ok(events),
            Action::EventsErr(error) => Err(error),
            _ => panic!("unexpected fake action for list_events"),
        }
    }
}

// ---- constructors ---------------------------------------------------------

pub(super) fn sub(value: &str) -> GoogleSub {
    GoogleSub::new(value).unwrap()
}

pub(super) fn account(value: &str) -> GoogleAccountKey {
    GoogleAccountKey::new(sub(value))
}

pub(super) fn cal_id(id: &str) -> GoogleCalendarId {
    GoogleCalendarId::new(id).unwrap()
}

fn cal_key(value: &str, id: &str) -> GoogleCalendarKey {
    GoogleCalendarKey::new(account(value), cal_id(id))
}

pub(super) fn tokens(value: &str, access: &str, refresh: Option<&str>) -> GoogleBoundTokens {
    GoogleBoundTokens::new(
        GoogleTokenBinding::new(
            GoogleClientId::new("client-A.apps.googleusercontent.com").unwrap(),
            sub(value),
        ),
        GoogleTokenSet::from_stored(
            access.to_owned(),
            refresh.map(str::to_owned),
            3600,
            GOOGLE_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        )
        .unwrap(),
    )
}

fn rebound(
    previous: &GoogleBoundTokens,
    access: &str,
    refresh: Option<&str>,
) -> GoogleBoundTokens {
    GoogleBoundTokens::new(
        previous.binding().clone(),
        GoogleTokenSet::from_stored(
            access.to_owned(),
            refresh.map(str::to_owned),
            3600,
            GOOGLE_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        )
        .unwrap(),
    )
}

pub(super) fn calendar(id: &str, role: GoogleAccessRole) -> GoogleCalendar {
    GoogleCalendar {
        id: cal_id(id),
        display_name: Some(format!("Calendar {id}")),
        access_role: role,
        hidden: false,
        selected: false,
        primary: false,
        deleted: false,
        time_zone: None,
    }
}

pub(super) fn event(id: &str, title: &str) -> GoogleDatedInstance {
    GoogleDatedInstance {
        event_id: GoogleEventId::new(id).unwrap(),
        title: title.to_owned(),
        location: None,
        time: GoogleInstanceTime::Utc {
            start: Utc.with_ymd_and_hms(2026, 12, 28, 10, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 28, 11, 0, 0).unwrap(),
        },
        transparent: false,
        tentative: false,
    }
}

// ---- coordinator helpers --------------------------------------------------

fn start_google(
    path: &Path,
    fake: &Arc<FakeGoogle>,
    clock: &Arc<ManualClock>,
    signal: &Arc<Signal>,
) -> CalendarCoordinator {
    let vault = CalendarVault::open(path, Arc::new(NoTransport)).unwrap();
    let signal_for_notify = signal.clone();
    let notify: ViewNotify = Arc::new(move |version| signal_for_notify.notify(version));
    CalendarCoordinator::start_with(
        vault,
        CoordinatorConfig {
            clock: clock.clone(),
            notify: Some(notify),
            google: Some(fake.clone()),
        },
    )
}

/// Clock seam for the synchronous-cancel tests: arms a one-shot block inside
/// the owner's next clock sample (so the mailbox behaviour is deterministic).
struct BlockingClock {
    inner: Arc<ManualClock>,
    gate: Arc<Gate>,
    armed: AtomicBool,
    entered: AtomicUsize,
}

impl BlockingClock {
    fn new(inner: Arc<ManualClock>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            gate: Gate::new(),
            armed: AtomicBool::new(false),
            entered: AtomicUsize::new(0),
        })
    }

    fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    fn is_entered(&self) -> bool {
        self.entered.load(Ordering::SeqCst) > 0
    }

    fn release(&self) {
        self.gate.release();
    }
}

impl CalendarClock for BlockingClock {
    fn now(&self) -> SystemTime {
        let t = self.inner.now();
        if self.armed.swap(false, Ordering::SeqCst) {
            self.entered.fetch_add(1, Ordering::SeqCst);
            self.gate.wait();
        }
        t
    }
}

fn start_google_with_clock(
    path: &Path,
    fake: &Arc<FakeGoogle>,
    clock: Arc<dyn CalendarClock>,
    signal: &Arc<Signal>,
) -> CalendarCoordinator {
    let vault = CalendarVault::open(path, Arc::new(NoTransport)).unwrap();
    let signal_for_notify = signal.clone();
    let notify: ViewNotify = Arc::new(move |version| signal_for_notify.notify(version));
    CalendarCoordinator::start_with(
        vault,
        CoordinatorConfig {
            clock,
            notify: Some(notify),
            google: Some(fake.clone()),
        },
    )
}

pub(super) fn gaccount<'a>(view: &'a CalendarView, value: &str) -> &'a GoogleAccountView {
    view.google_account(&account(value)).expect("google account")
}

pub(super) fn gcal<'a>(view: &'a CalendarView, value: &str, id: &str) -> &'a GoogleCalendarView {
    gaccount(view, value)
        .calendars
        .iter()
        .find(|calendar| calendar.calendar_id == cal_id(id))
        .expect("google calendar")
}

fn gsession(view: &CalendarView, value: &str) -> CalendarSession {
    gaccount(view, value).calendar_session()
}

pub(super) fn gtarget(view: &CalendarView, value: &str, id: &str) -> CalendarCollectionTarget {
    CalendarCollectionTarget::new(
        gsession(view, value),
        CalendarCollectionKey::Google(cal_key(value, id)),
    )
    .unwrap()
}

/// Connect, list two calendars, select cal-main and wait for its snapshot.
fn connected_with_event(
    coordinator: &CalendarCoordinator,
    signal: &Signal,
    fake: &Arc<FakeGoogle>,
) {
    fake.set_calendars(vec![
        calendar("cal-main", GoogleAccessRole::Owner),
        calendar("cal-other", GoogleAccessRole::Reader),
    ]);
    fake.set_events("cal-main", vec![event("e1", "Event-1")]);
    coordinator
        .google_connect(tokens("sub-A", "access-1", Some("refresh-1")))
        .unwrap();
    wait_for(coordinator, signal, "google calendars listed", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.calendars.len() == 2)
    });
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), true)
        .unwrap();
    wait_for(coordinator, signal, "google main ready", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.calendars.iter().any(|calendar| {
                calendar.calendar_id == cal_id("cal-main")
                    && calendar.status == CollectionStatus::Ready
                    && !calendar.instances.is_empty()
            })
        })
    });
}

// ---- tests ----------------------------------------------------------------

#[test]
fn google_connect_lists_calendars_selects_and_publishes_only_visible_current_week() {
    let dir = TestDir::new("gconnect");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();

    fake.set_calendars(vec![
        calendar("cal-main", GoogleAccessRole::Owner),
        calendar("cal-other", GoogleAccessRole::Reader),
    ]);
    fake.set_events("cal-main", vec![event("e1", "Event-1")]);
    coordinator
        .google_connect(tokens("sub-A", "access-1", Some("refresh-1")))
        .unwrap();
    let view = wait_for(&coordinator, &signal, "google calendars listed", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.calendars.len() == 2 && account.next_refresh_at.is_some())
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.auth_state, GoogleAuthState::Active);
    assert!(!ga.paused);
    assert_eq!(ga.interval_minutes, 5);
    assert!(!ga.deleting);
    assert!(!ga.in_flight);
    assert_eq!(ga.last_full_success, Some(t0()));
    assert_eq!(ga.last_full_success_age, Some(Duration::ZERO));
    assert_eq!(ga.last_attempt_at, Some(t0()));
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(300)));
    assert!(ga.error.is_none());
    assert!(ga.storage_error.is_none());
    assert!(ga.session.get() >= 1);
    for calendar in &ga.calendars {
        assert_eq!(calendar.status, CollectionStatus::NotSelected);
        assert_eq!(calendar.week, None);
        assert!(calendar.instances.is_empty());
    }
    assert!(view.visible_google_calendars().is_empty());
    assert_eq!(fake.calls(), vec![Call::List("access-1".to_owned())]);
    let empty_cycle_end = t0();

    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), true)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "google main ready", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.calendars.iter().any(|calendar| {
                calendar.calendar_id == cal_id("cal-main")
                    && calendar.status == CollectionStatus::Ready
                    && !calendar.instances.is_empty()
            })
        })
    });
    let main = gcal(&view, "sub-A", "cal-main");
    assert_eq!(main.week, Some(*current_zone().calendar_week()));
    assert_eq!(main.instances.len(), 1);
    assert_eq!(main.instances[0].title, "Event-1");
    assert_eq!(main.last_success_at, Some(t0()));
    assert_eq!(main.last_success_age, Some(Duration::ZERO));
    assert_eq!(main.last_attempt_at, Some(t0()));
    assert!(main.error.is_none());
    assert_eq!(main.next_attempt_at, Some(t0() + Duration::from_secs(300)));
    let other = gcal(&view, "sub-A", "cal-other");
    assert_eq!(other.status, CollectionStatus::NotSelected);
    assert_eq!(other.week, None);
    assert!(other.instances.is_empty());
    assert_eq!(view.visible_google_calendars().len(), 1);
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.last_full_success, Some(t0()));
    assert_eq!(ga.last_full_success_age, Some(Duration::ZERO));
    assert!(view.google_account(&account("sub-A")).is_some());
    // A calendar list is re-read each cycle; the selected calendar's events
    // were read with the stored access token.
    assert!(fake.calls().contains(&Call::Events(
        "access-1".to_owned(),
        "cal-main".to_owned()
    )));
    assert_eq!(fake.count(|call| matches!(call, Call::List(_))), 2);
    let _ = empty_cycle_end;

    // The Google style is published under the stable account+calendarId key.
    let style = CalendarStyle::new([1, 2, 3], 7);
    coordinator
        .google_set_style(gtarget(&coordinator.view(), "sub-A", "cal-main"), style)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "google style", |view| {
        view.style_for_key(&CalendarCollectionKey::Google(cal_key("sub-A", "cal-main"))) == style
    });
    assert!(view.styles.iter().any(|entry| {
        entry.key == CalendarCollectionKey::Google(cal_key("sub-A", "cal-main"))
    }));

    // Visibility is independent of selection and takes no ring slot.
    coordinator
        .google_set_visible(gtarget(&coordinator.view(), "sub-A", "cal-main"), false)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "google hidden", |view| {
        !gcal(view, "sub-A", "cal-main").visible
    });
    assert!(view.visible_google_calendars().is_empty());
    assert_eq!(gcal(&view, "sub-A", "cal-main").instances.len(), 1);
    coordinator
        .google_set_visible(gtarget(&coordinator.view(), "sub-A", "cal-main"), true)
        .unwrap();
    wait_for(&coordinator, &signal, "google visible again", |view| {
        view.visible_google_calendars().len() == 1
    });

    // Deselecting clears the snapshot and publishes no stale instances.
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), false)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "google deselected", |view| {
        let calendar = gcal(view, "sub-A", "cal-main");
        !calendar.selected && calendar.instances.is_empty()
    });
    let main = gcal(&view, "sub-A", "cal-main");
    assert_eq!(main.status, CollectionStatus::NotSelected);
    assert_eq!(main.week, None);
    assert!(view.visible_google_calendars().is_empty());

    // Debug never prints tokens, ids or titles.
    let printed = format!(
        "{:?} {:?} {:?}",
        view, view.google_accounts, view.google_accounts[0].calendars
    );
    for secret in ["access-1", "refresh-1", "sub-A", "cal-main", "Event-1"] {
        assert!(!printed.contains(secret), "{secret} leaked through Debug");
    }
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_pause_interval_manual_refresh_and_copy_age_are_independent() {
    let dir = TestDir::new("gpause");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    let lists_after_setup = fake.count(|call| matches!(call, Call::List(_)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(299));
    assert_eq!(fake.count(|call| matches!(call, Call::List(_))), lists_after_setup);

    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "second cycle", |view| {
        gcal(view, "sub-A", "cal-main").last_success_at == Some(t0() + Duration::from_secs(300))
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.last_full_success, Some(t0() + Duration::from_secs(300)));
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(600)));

    // Pause stops automatic cycles and keeps the copy.
    coordinator
        .google_set_paused(gsession(&coordinator.view(), "sub-A"), true)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "google paused", |view| {
        gaccount(view, "sub-A").paused
    });
    assert_eq!(gaccount(&view, "sub-A").next_refresh_at, None);
    let calls_before = fake.calls().len();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(900));
    assert_eq!(fake.calls().len(), calls_before, "paused: no automatic request");
    let view = coordinator.view();
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances[0].title,
        "Event-1",
        "the paused copy stays available"
    );

    // Manual refresh still works while paused.
    coordinator.google_refresh_now(gsession(&coordinator.view(), "sub-A")).unwrap();
    let view = wait_for(&coordinator, &signal, "manual while paused", |view| {
        gcal(view, "sub-A", "cal-main").last_success_at == Some(t0() + Duration::from_secs(900))
    });
    assert!(gaccount(&view, "sub-A").paused);

    // Age of the copy grows with the clock without any request.
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(960));
    let view = coordinator.view();
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").last_success_age,
        Some(Duration::from_secs(60))
    );
    assert_eq!(
        gaccount(&view, "sub-A").last_full_success_age,
        Some(Duration::from_secs(60))
    );
    assert_eq!(fake.calls().len(), calls_before + 2); // one manual list+events cycle

    // Interval persists and is applied to the next schedule.
    coordinator
        .google_set_interval_minutes(gsession(&coordinator.view(), "sub-A"), 10)
        .unwrap();
    wait_for(&coordinator, &signal, "google interval", |view| {
        gaccount(view, "sub-A").interval_minutes == 10
    });
    coordinator
        .google_set_paused(gsession(&coordinator.view(), "sub-A"), false)
        .unwrap();
    wait_for(&coordinator, &signal, "google unpaused", |view| {
        !gaccount(view, "sub-A").paused
    });
    let view = wait_for(&coordinator, &signal, "cycle after unpause", |view| {
        gcal(view, "sub-A", "cal-main").last_success_at == Some(t0() + Duration::from_secs(960))
    });
    assert_eq!(
        gaccount(&view, "sub-A").next_refresh_at,
        Some(t0() + Duration::from_secs(960) + Duration::from_secs(600))
    );
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_partial_failure_keeps_other_snapshots_and_does_not_advance_full_success() {
    let dir = TestDir::new("gpartial");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_calendars(vec![
        calendar("cal-a", GoogleAccessRole::Owner),
        calendar("cal-b", GoogleAccessRole::Reader),
    ]);
    fake.set_events("cal-a", vec![event("ea", "A1")]);
    coordinator
        .google_connect(tokens("sub-A", "access-1", Some("refresh-1")))
        .unwrap();
    wait_for(&coordinator, &signal, "listed", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.calendars.len() == 2)
    });
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-a"), true)
        .unwrap();
    wait_for(&coordinator, &signal, "a ready", |view| {
        gcal(view, "sub-A", "cal-a").status == CollectionStatus::Ready
    });
    // One full success for cal-a alone at t0+300.
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "full success at 300", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.last_full_success == Some(t0() + Duration::from_secs(300))
        })
    });
    assert_eq!(
        gaccount(&view, "sub-A").last_full_success,
        Some(t0() + Duration::from_secs(300))
    );

    // Now select cal-b whose events read fails: cal-a still succeeds.
    fake.push_events(
        "cal-b",
        Action::EventsErr(GoogleCalendarError::Transport(GoogleHttpError::Timeout)),
    );
    clock.set(t0() + Duration::from_secs(400));
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-b"), true)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "partial failure", |view| {
        gcal(view, "sub-A", "cal-b").status == CollectionStatus::Failed
            && gcal(view, "sub-A", "cal-a").last_success_at == Some(t0() + Duration::from_secs(400))
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(
        ga.last_full_success,
        Some(t0() + Duration::from_secs(300)),
        "a partially failed cycle must not advance the full-success time"
    );
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(700)));
    assert_eq!(ga.last_attempt_at, Some(t0() + Duration::from_secs(400)));
    let b = gcal(&view, "sub-A", "cal-b");
    assert_eq!(
        b.error,
        Some(GoogleCalendarError::Transport(GoogleHttpError::Timeout))
    );
    assert_eq!(b.instances.len(), 0);
    assert_eq!(b.week, None);
    let a = gcal(&view, "sub-A", "cal-a");
    assert_eq!(a.instances.len(), 1);
    assert_eq!(a.instances[0].title, "A1");
    assert_eq!(a.last_success_at, Some(t0() + Duration::from_secs(400)));

    // Fix cal-b: the next complete cycle advances the full-success time and
    // clears the per-calendar error.
    fake.set_events("cal-b", vec![event("eb", "B1")]);
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(700));
    let view = wait_for(&coordinator, &signal, "recovered", |view| {
        gcal(view, "sub-A", "cal-b").status == CollectionStatus::Ready
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.last_full_success, Some(t0() + Duration::from_secs(700)));
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(1000)));
    assert!(gcal(&view, "sub-A", "cal-b").error.is_none());
    assert_eq!(gcal(&view, "sub-A", "cal-b").instances[0].title, "B1");
    assert_eq!(view.visible_google_calendars().len(), 2);

    // A temporary failure keeps the previous copy and its fetch time.
    fake.push_events(
        "cal-b",
        Action::EventsErr(GoogleCalendarError::Transport(GoogleHttpError::Network)),
    );
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(1000));
    let view = wait_for(&coordinator, &signal, "b failed again", |view| {
        gcal(view, "sub-A", "cal-b").status == CollectionStatus::Failed
    });
    let b = gcal(&view, "sub-A", "cal-b");
    assert_eq!(b.instances[0].title, "B1");
    assert_eq!(b.last_success_at, Some(t0() + Duration::from_secs(700)));
    assert_eq!(b.last_success_age, Some(Duration::from_secs(300)));
    assert!(b.error.is_some());
    assert_eq!(
        gaccount(&view, "sub-A").last_full_success,
        Some(t0() + Duration::from_secs(700))
    );

    // A failed calendarList read replaces nothing: the old list and its
    // snapshots stay, the account shows the list error and retries later.
    fake.push_list(Action::ListErr(GoogleCalendarError::MalformedResponse));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(1300));
    let view = wait_for(&coordinator, &signal, "list failed", |view| {
        gaccount(view, "sub-A").error.is_some()
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.calendars.len(), 2, "the old list is still published");
    assert_eq!(
        ga.error,
        Some(GoogleAccountError::Calendar(GoogleCalendarError::MalformedResponse))
    );
    assert_eq!(
        ga.last_full_success,
        Some(t0() + Duration::from_secs(700))
    );
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(1600)));
    assert_eq!(gcal(&view, "sub-A", "cal-a").instances.len(), 1);
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_empty_success_clears_the_ring_but_keeps_an_empty_snapshot() {
    let dir = TestDir::new("gempty");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    assert_eq!(coordinator.view().visible_google_calendars().len(), 1);

    fake.set_events("cal-main", Vec::new());
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "empty success", |view| {
        let calendar = gcal(view, "sub-A", "cal-main");
        calendar.status == CollectionStatus::Ready && calendar.instances.is_empty()
    });
    let main = gcal(&view, "sub-A", "cal-main");
    assert_eq!(main.week, Some(*current_zone().calendar_week()));
    assert!(main.instances.is_empty());
    assert_eq!(main.last_success_at, Some(t0() + Duration::from_secs(300)));
    assert!(main.error.is_none());
    assert!(view.visible_google_calendars().is_empty());
    assert_eq!(
        gaccount(&view, "sub-A").last_full_success,
        Some(t0() + Duration::from_secs(300))
    );
    coordinator.shutdown();
    coordinator.join_owner();
}


#[test]
fn google_401_uses_one_shared_refresh_and_retries_with_the_new_access_token() {
    let dir = TestDir::new("g401");
    let fake = FakeGoogle::new();
    fake.set_calendars(vec![calendar("cal-main", GoogleAccessRole::Owner)]);
    fake.set_events("cal-main", vec![event("e1", "Event-1")]);
    fake.push_list(Action::ListErr(GoogleCalendarError::Unauthorized));
    fake.push_refresh(Action::Refresh(tokens("sub-A", "access-2", Some("refresh-2"))));
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    coordinator
        .google_connect(tokens("sub-A", "access-1", Some("refresh-1")))
        .unwrap();
    let view = wait_for(&coordinator, &signal, "after refresh", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.auth_state == GoogleAuthState::Active
                && account.last_full_success == Some(t0())
                && account.calendars.len() == 1
        })
    });
    assert!(gaccount(&view, "sub-A").error.is_none());
    assert_eq!(
        fake.calls(),
        vec![
            Call::List("access-1".to_owned()),
            Call::Refresh("refresh-1".to_owned()),
            Call::List("access-2".to_owned()),
        ],
        "401 -> one refresh -> one retry with the new access token"
    );
    assert_eq!(fake.count(|call| matches!(call, Call::Refresh(_))), 1);

    // The refreshed access token is also used for the next cycle.
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), true)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "events with refreshed token", |view| {
        gcal(view, "sub-A", "cal-main").status == CollectionStatus::Ready
    });
    assert_eq!(gcal(&view, "sub-A", "cal-main").instances[0].title, "Event-1");
    assert!(fake.calls().contains(&Call::Events(
        "access-2".to_owned(),
        "cal-main".to_owned()
    )));
    assert_eq!(fake.count(|call| matches!(call, Call::Refresh(_))), 1);
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_second_401_after_the_shared_refresh_requires_login_and_hides_snapshots() {
    let dir = TestDir::new("g401twice");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    assert_eq!(coordinator.view().visible_google_calendars().len(), 1);

    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Unauthorized),
    );
    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Unauthorized),
    );
    fake.push_refresh(Action::Refresh(tokens("sub-A", "access-2", Some("refresh-2"))));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "login required", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.auth_state == GoogleAuthState::LoginRequired)
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.error, Some(GoogleAccountError::ReauthRequired));
    assert_eq!(ga.next_refresh_at, None);
    assert!(!ga.in_flight);
    let main = gcal(&view, "sub-A", "cal-main");
    assert_eq!(main.instances.len(), 0, "revoked data is hidden");
    assert_eq!(main.week, None);
    assert_eq!(main.status, CollectionStatus::Unauthorized);
    assert!(view.visible_google_calendars().is_empty());
    assert_eq!(fake.count(|call| matches!(call, Call::Refresh(_))), 1);

    let calls = fake.calls().len();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(2000));
    assert_eq!(fake.calls().len(), calls, "no retry without a new sign-in");
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_invalid_grant_requires_login_and_clears_snapshots() {
    let dir = TestDir::new("ginvalid");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Unauthorized),
    );
    fake.push_refresh(Action::RefreshErr(GoogleLoginError::InvalidGrant));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "invalid_grant", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.auth_state == GoogleAuthState::LoginRequired)
    });
    assert_eq!(
        gaccount(&view, "sub-A").error,
        Some(GoogleAccountError::ReauthRequired)
    );
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());
    assert_eq!(gcal(&view, "sub-A", "cal-main").week, None);
    assert!(view.visible_google_calendars().is_empty());
    let calls = fake.calls().len();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(900));
    assert_eq!(fake.calls().len(), calls);
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_confirmed_temporary_refresh_keeps_the_old_token_but_a_lost_result_blocks_it() {
    let dir = TestDir::new("gtemp");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    // A definitive 503 at the token endpoint: no rotation, old token survives.
    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Unauthorized),
    );
    fake.push_refresh(Action::RefreshErr(GoogleLoginError::TokenEndpointStatus(503)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "temporary refresh failure", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.error == Some(GoogleAccountError::RefreshTemporary))
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.auth_state, GoogleAuthState::Active);
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(360)));
    assert_eq!(ga.retry_after_until, Some(t0() + Duration::from_secs(360)));
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances.len(),
        1,
        "the copy stays during a temporary failure"
    );

    // Backoff ends: the next cycle still uses the old access token.
    let lists_before = fake.count(|call| call == &Call::List("access-1".to_owned()));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(360));
    let view = wait_for(&coordinator, &signal, "old token recovered", |view| {
        let account = match view.google_account(&account("sub-A")) {
            Some(account) => account,
            None => return false,
        };
        account.error.is_none()
            && account.last_full_success == Some(t0() + Duration::from_secs(360))
    });
    assert_eq!(
        fake.count(|call| call == &Call::List("access-1".to_owned())),
        lists_before + 1,
        "the old access token is still active after a proven temporary refusal"
    );
    assert_eq!(gaccount(&view, "sub-A").retry_after_until, None);
    assert_eq!(gaccount(&view, "sub-A").next_refresh_at, Some(t0() + Duration::from_secs(660)));

    // An interrupted refresh (timeout, no answer) may have rotated the token.
    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Unauthorized),
    );
    fake.push_refresh(Action::RefreshErr(GoogleLoginError::Transport(
        GoogleHttpError::Timeout,
    )));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(660));
    let view = wait_for(&coordinator, &signal, "refresh result lost", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.auth_state == GoogleAuthState::RotationPending
                && account.error == Some(GoogleAccountError::RefreshResultLost)
        })
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.error, Some(GoogleAccountError::RefreshResultLost));
    assert_eq!(ga.next_refresh_at, None);
    let calls = fake.calls().len();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(3000));
    assert_eq!(fake.calls().len(), calls, "the old token is never used again");

    // Restart: the durable RotationPending marker still blocks the old token.
    coordinator.shutdown();
    coordinator.join_owner();
    let restarted = start_google(&dir.vault_path(), &fake, &clock, &signal);
    let view = wait_for(&restarted, &signal, "restarted rotation pending", |view| {
        view.google_account(&account("sub-A")).is_some()
    });
    assert_eq!(gaccount(&view, "sub-A").auth_state, GoogleAuthState::RotationPending);
    clock.set(t0() + Duration::from_secs(4000));
    restarted.tick().unwrap();
    thread::sleep(Duration::from_millis(80));
    assert_eq!(fake.calls().len(), calls, "no refresh with the burnt token after restart");

    // A new interactive sign-in of the same sub recovers the account.
    restarted
        .google_connect(tokens("sub-A", "access-9", Some("refresh-9")))
        .unwrap();
    let view = wait_for(&restarted, &signal, "recovered after sign in", |view| {
        gaccount(view, "sub-A").auth_state == GoogleAuthState::Active
            && gaccount(view, "sub-A").error.is_none()
    });
    assert_eq!(gaccount(&view, "sub-A").session.get() >= 1, true);
    restarted.shutdown();
    restarted.join_owner();
}

#[test]
fn google_rate_limit_backoff_with_retry_after_is_not_bypassed_by_manual_refresh() {
    let dir = TestDir::new("gbackoff");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::QuotaExceeded {
            retry_after: Some(GoogleRetryAfter::Seconds(120)),
        }),
    );
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "quota", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.retry_after_until.is_some())
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.retry_after_until, Some(t0() + Duration::from_secs(420)));
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(420)));
    assert!(matches!(
        ga.error,
        None
    ));
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").error,
        Some(GoogleCalendarError::QuotaExceeded {
            retry_after: Some(GoogleRetryAfter::Seconds(120))
        })
    );
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances.len(),
        1,
        "the copy stays on a quota error"
    );

    let calls = fake.calls().len();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(419));
    coordinator.google_refresh_now(gsession(&coordinator.view(), "sub-A")).unwrap();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(419));
    assert_eq!(fake.calls().len(), calls, "manual refresh never bypasses the gate");

    // The first deadline is the larger of the 1-minute exponent and Retry-After.
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(420));
    let view = wait_for(&coordinator, &signal, "quota cleared", |view| {
        gaccount(view, "sub-A").retry_after_until.is_none()
            && gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(420))
    });
    assert_eq!(gaccount(&view, "sub-A").next_refresh_at, Some(t0() + Duration::from_secs(720)));

    // An HTTP-date Retry-After and a 5xx also grow the delay.
    let at: DateTime<Utc> = (t0() + Duration::from_secs(810)).into();
    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Server {
            status: 503,
            retry_after: Some(GoogleRetryAfter::At(at)),
        }),
    );
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(720));
    let view = wait_for(&coordinator, &signal, "503 gate", |view| {
        gaccount(view, "sub-A").retry_after_until == Some(t0() + Duration::from_secs(810))
    });
    assert_eq!(
        gaccount(&view, "sub-A").next_refresh_at,
        Some(t0() + Duration::from_secs(810))
    );
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(810));
    let view = wait_for(&coordinator, &signal, "after 503", |view| {
        gaccount(view, "sub-A").retry_after_until.is_none()
            && gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(810))
    });
    assert_eq!(gaccount(&view, "sub-A").next_refresh_at, Some(t0() + Duration::from_secs(1110)));
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_zone_change_and_wake_discard_in_flight_answers() {
    let dir = TestDir::new("gstale");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    // Week/zone change while the calendarList answer is still in flight.
    let gate = Gate::new();
    fake.push_list(Action::Hold(
        gate.clone(),
        Arc::new(Action::List(vec![calendar("cal-old", GoogleAccessRole::Owner)])),
    ));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    wait_for(&coordinator, &signal, "list in flight", |view| {
        gaccount(view, "sub-A").in_flight
    });
    let next_zone = next_week_zone();
    coordinator.set_zone(Some(next_zone.clone())).unwrap();
    wait_for(&coordinator, &signal, "new zone bound", |view| {
        view.zone.as_ref().map(|zone| zone.version()) == Some(next_zone.version())
    });
    gate.release();
    let view = wait_for(&coordinator, &signal, "new week snapshot", |view| {
        view.zone.as_ref().map(|zone| zone.version()) == Some(next_zone.version())
            && gcal(view, "sub-A", "cal-main").status == CollectionStatus::Ready
            && gcal(view, "sub-A", "cal-main").last_success_at == Some(t0() + Duration::from_secs(300))
    });
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").week,
        Some(*next_zone.calendar_week())
    );
    assert!(
        !gaccount(&view, "sub-A")
            .calendars
            .iter()
            .any(|calendar| calendar.calendar_id == cal_id("cal-old")),
        "the stale calendarList answer from the old epoch was discarded"
    );
    assert_eq!(gaccount(&view, "sub-A").calendars.len(), 2);

    // Wake (sleep resume / clock jump) during another in-flight answer.
    let gate = Gate::new();
    fake.push_list(Action::Hold(
        gate.clone(),
        Arc::new(Action::List(vec![calendar("cal-old", GoogleAccessRole::Owner)])),
    ));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(600));
    wait_for(&coordinator, &signal, "list in flight before wake", |view| {
        gaccount(view, "sub-A").in_flight
    });
    coordinator.wake().unwrap();
    gate.release();
    let view = wait_for(&coordinator, &signal, "woke and resynced", |view| {
        !gaccount(view, "sub-A").in_flight
            && gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(600))
    });
    assert!(
        !gaccount(&view, "sub-A")
            .calendars
            .iter()
            .any(|calendar| calendar.calendar_id == cal_id("cal-old")),
        "the stale answer after wake was discarded"
    );
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances[0].title,
        "Event-1"
    );
    coordinator.shutdown();
    coordinator.join_owner();
}


#[test]
fn google_late_answers_after_disconnect_and_same_sub_relogin_are_ignored() {
    let dir = TestDir::new("glate");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_calendars(vec![calendar("cal-main", GoogleAccessRole::Owner)]);
    fake.set_events("cal-main", vec![event("e1", "Event-1")]);

    let gate = Gate::new();
    fake.push_list(Action::Hold(gate.clone(), Arc::new(Action::Default)));
    coordinator
        .google_connect(tokens("sub-A", "access-1", Some("refresh-1")))
        .unwrap();
    wait_for(&coordinator, &signal, "connected in flight", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.in_flight)
    });
    coordinator.google_disconnect(gsession(&coordinator.view(), "sub-A")).unwrap();
    let view = wait_for(&coordinator, &signal, "disconnected", |view| {
        view.google_accounts.is_empty()
    });
    assert!(view.google_accounts.is_empty());
    let seen = view.version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late answer after disconnect", |view| {
        view.version > seen
    });
    assert!(
        view.google_accounts.is_empty(),
        "a late answer must not resurrect a disconnected account"
    );

    // Reconnect the same verified sub: a fresh session is created.
    coordinator
        .google_connect(tokens("sub-A", "access-2", Some("refresh-2")))
        .unwrap();
    let view = wait_for(&coordinator, &signal, "reconnected", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.calendars.len() == 1)
    });
    let first_session = gaccount(&view, "sub-A").session;
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), true)
        .unwrap();
    wait_for(&coordinator, &signal, "reconnected ready", |view| {
        gcal(view, "sub-A", "cal-main").status == CollectionStatus::Ready
    });

    // Another same-sub login while an events answer is in flight replaces the
    // session generation: the old answer must not be published.
    let gate = Gate::new();
    fake.push_events(
        "cal-main",
        Action::Hold(
            gate.clone(),
            Arc::new(Action::Events(vec![event("old", "Old-answer")])),
        ),
    );
    let events_before = fake.count(|call| matches!(call, Call::Events(_, _)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    wait_until("the events request reached the fake", || {
        fake.count(|call| matches!(call, Call::Events(_, _))) > events_before
    });
    coordinator
        .google_connect(tokens("sub-A", "access-3", Some("refresh-3")))
        .unwrap();
    wait_for(&coordinator, &signal, "new session", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.session != first_session)
    });
    let view = wait_for(&coordinator, &signal, "new session synced", |view| {
        gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(300))
            && !gcal(view, "sub-A", "cal-main").instances.is_empty()
    });
    assert_eq!(
        gaccount(&view, "sub-A").last_full_success,
        Some(t0() + Duration::from_secs(300))
    );
    assert_eq!(gcal(&view, "sub-A", "cal-main").instances[0].title, "Event-1");
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late answer after relogin", |view| {
        view.version > seen
    });
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances[0].title,
        "Event-1",
        "an answer of the previous session generation is ignored"
    );
    assert!(fake.calls().contains(&Call::Events(
        "access-3".to_owned(),
        "cal-main".to_owned()
    )));
    coordinator.shutdown();
    coordinator.join_owner();
}

#[cfg(windows)]
fn lock_exclusively(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
#[test]
fn google_write_failures_never_publish_a_new_success_and_rights_loss_still_hides() {
    let dir = TestDir::new("gwritefail");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    // A successful network result whose save fails is not a success.
    let gate = Gate::new();
    fake.push_events(
        "cal-main",
        Action::Hold(
            gate.clone(),
            Arc::new(Action::Events(vec![event("e2", "New-1")])),
        ),
    );
    let events_before = fake.count(|call| matches!(call, Call::Events(_, _)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    wait_until("the events request reached the fake", || {
        fake.count(|call| matches!(call, Call::Events(_, _))) > events_before
    });
    let lock = lock_exclusively(&dir.vault_path());
    gate.release();
    let view = wait_for(&coordinator, &signal, "failed save reported", |view| {
        gaccount(view, "sub-A").storage_error == Some(StorageFailure::Save)
    });
    let main = gcal(&view, "sub-A", "cal-main");
    assert_eq!(main.instances[0].title, "Event-1");
    assert_eq!(main.last_success_at, Some(t0()));
    assert_eq!(gaccount(&view, "sub-A").last_full_success, Some(t0()));
    drop(lock);

    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(600));
    let view = wait_for(&coordinator, &signal, "recovered after unlock", |view| {
        gaccount(view, "sub-A").storage_error.is_none()
            && gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(600))
    });
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances[0].title,
        "Event-1"
    );

    // Confirmed access loss hides the snapshot even when the protective write
    // itself fails: the in-memory state must not keep showing revoked data.
    let gate = Gate::new();
    fake.push_events(
        "cal-main",
        Action::Hold(gate.clone(), Arc::new(Action::EventsErr(GoogleCalendarError::AccessLost))),
    );
    let events_before = fake.count(|call| matches!(call, Call::Events(_, _)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(900));
    wait_until("the access-loss events request reached the fake", || {
        fake.count(|call| matches!(call, Call::Events(_, _))) > events_before
    });
    let lock = lock_exclusively(&dir.vault_path());
    gate.release();
    let view = wait_for(&coordinator, &signal, "revoked data hidden", |view| {
        gcal(view, "sub-A", "cal-main").error == Some(GoogleCalendarError::AccessLost)
    });
    let main = gcal(&view, "sub-A", "cal-main");
    assert!(main.instances.is_empty(), "revoked snapshot must not stay published");
    assert_eq!(main.week, None);
    assert_eq!(main.status, CollectionStatus::Failed);
    assert_eq!(main.last_success_at, None);
    assert_eq!(gaccount(&view, "sub-A").storage_error, Some(StorageFailure::Save));
    assert!(view.visible_google_calendars().is_empty());
    drop(lock);

    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(1200));
    let view = wait_for(&coordinator, &signal, "access loss recovered", |view| {
        gcal(view, "sub-A", "cal-main").status == CollectionStatus::Ready
    });
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances[0].title,
        "Event-1"
    );
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_restart_restores_the_snapshot_without_network_and_shows_its_age() {
    let dir = TestDir::new("grestart");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    let view = coordinator.view();
    assert_eq!(gaccount(&view, "sub-A").last_full_success, Some(t0()));
    coordinator.shutdown();
    coordinator.join_owner();

    // Reopen the same vault with no Google adapter at all: no request can be
    // made, yet the last copy and its age are published.
    clock.set(t0() + Duration::from_secs(120));
    let vault = CalendarVault::open(&dir.vault_path(), Arc::new(NoTransport)).unwrap();
    let notify_signal = signal.clone();
    let notify: ViewNotify = Arc::new(move |version| notify_signal.notify(version));
    let restarted = CalendarCoordinator::start_with(
        vault,
        CoordinatorConfig {
            clock: clock.clone(),
            notify: Some(notify),
            google: None,
        },
    );
    // The copy still belongs to the verified week; with a zone bound it is
    // visible without any network and the snapshot age is its fetch age.
    restarted.set_zone(Some(current_zone())).unwrap();
    let view = wait_for(&restarted, &signal, "restored without network", |view| {
        view.zone.is_some()
            && view.google_accounts.len() == 1
            && view.visible_google_calendars().len() == 1
    });
    let main = gcal(&view, "sub-A", "cal-main");
    assert_eq!(main.instances.len(), 1);
    assert_eq!(main.instances[0].title, "Event-1");
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.auth_state, GoogleAuthState::Active);
    assert_eq!(ga.last_full_success, Some(t0()));
    assert_eq!(ga.last_full_success_age, Some(Duration::from_secs(120)));
    assert_eq!(ga.next_refresh_at, None, "no adapter: no scheduled network");
    assert!(!ga.in_flight);
    assert!(ga.error.is_none());
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").last_success_age,
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").last_success_at,
        Some(t0())
    );
    assert_eq!(gaccount(&view, "sub-A").next_refresh_at, None);
    restarted.shutdown();
    restarted.join_owner();
}

#[test]
fn google_accounts_are_independent_and_manual_requests_coalesce() {
    let dir = TestDir::new("gindep");
    let fake = FakeGoogle::new();
    fake.set_calendars(vec![calendar("cal-main", GoogleAccessRole::Owner)]);
    fake.set_events("cal-main", vec![event("e1", "Event-1")]);
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();

    coordinator
        .google_connect(tokens("sub-A", "access-A1", Some("refresh-A1")))
        .unwrap();
    wait_for(&coordinator, &signal, "account A listed", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.calendars.len() == 1)
    });
    coordinator
        .google_connect(tokens("sub-B", "access-B1", Some("refresh-B1")))
        .unwrap();
    wait_for(&coordinator, &signal, "both accounts listed", |view| {
        view.google_accounts.len() == 2
            && view
                .google_accounts
                .iter()
                .all(|account| account.calendars.len() == 1)
    });
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), true)
        .unwrap();
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-B", "cal-main"), true)
        .unwrap();
    wait_for(&coordinator, &signal, "both ready", |view| {
        gcal(view, "sub-A", "cal-main").status == CollectionStatus::Ready
            && gcal(view, "sub-B", "cal-main").status == CollectionStatus::Ready
    });

    // sub-A's next calendarList answer is held: sub-B must complete anyway.
    let gate = Gate::new();
    fake.push_list(Action::Hold(gate.clone(), Arc::new(Action::Default)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "B independent of held A", |view| {
        gcal(view, "sub-A", "cal-main").status == CollectionStatus::InFlight
            && gaccount(view, "sub-B").last_full_success == Some(t0() + Duration::from_secs(300))
    });
    assert!(gaccount(&view, "sub-A").in_flight);
    assert_eq!(
        gcal(&view, "sub-B", "cal-main").last_success_at,
        Some(t0() + Duration::from_secs(300))
    );

    // Manual requests while A is busy coalesce into one pending cycle; no
    // second operation is sent for the same account yet.
    let a_lists = fake.count(|call| call == &Call::List("access-A1".to_owned()));
    coordinator.google_refresh_now(gsession(&coordinator.view(), "sub-A")).unwrap();
    coordinator.google_refresh_now(gsession(&coordinator.view(), "sub-A")).unwrap();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    assert_eq!(
        fake.count(|call| call == &Call::List("access-A1".to_owned())),
        a_lists,
        "no concurrent second operation for the same account"
    );
    gate.release();
    let view = wait_for(&coordinator, &signal, "coalesced manual cycle", |view| {
        !gaccount(view, "sub-A").in_flight
            && fake.count(|call| call == &Call::List("access-A1".to_owned())) == a_lists + 1
    });
    assert_eq!(
        gaccount(&view, "sub-A").last_full_success,
        Some(t0() + Duration::from_secs(300))
    );
    assert_eq!(
        gaccount(&view, "sub-A").next_refresh_at,
        Some(t0() + Duration::from_secs(600))
    );
    assert_eq!(
        gaccount(&view, "sub-B").last_full_success,
        Some(t0() + Duration::from_secs(300))
    );
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_sign_out_hides_tokens_and_snapshots_and_late_answers_are_ignored() {
    let dir = TestDir::new("gsignout");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    let gate = Gate::new();
    fake.push_list(Action::Hold(
        gate.clone(),
        Arc::new(Action::List(vec![calendar("cal-old", GoogleAccessRole::Owner)])),
    ));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    wait_for(&coordinator, &signal, "in flight before sign out", |view| {
        gaccount(view, "sub-A").in_flight
    });
    coordinator.google_sign_out(gsession(&coordinator.view(), "sub-A")).unwrap();
    let view = wait_for(&coordinator, &signal, "signed out", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.auth_state == GoogleAuthState::LoginRequired)
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.error, Some(GoogleAccountError::ReauthRequired));
    assert_eq!(ga.next_refresh_at, None);
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());
    assert_eq!(gcal(&view, "sub-A", "cal-main").week, None);
    assert!(view.visible_google_calendars().is_empty());

    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late answer after sign out", |view| {
        view.version > seen
    });
    assert_eq!(
        gaccount(&view, "sub-A").auth_state,
        GoogleAuthState::LoginRequired
    );
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());
    assert!(!gaccount(&view, "sub-A")
        .calendars
        .iter()
        .any(|calendar| calendar.calendar_id == cal_id("cal-old")));

    let calls = fake.calls().len();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(1000));
    assert_eq!(fake.calls().len(), calls);

    coordinator
        .google_connect(tokens("sub-A", "access-2", Some("refresh-2")))
        .unwrap();
    let view = wait_for(&coordinator, &signal, "signed in again", |view| {
        gaccount(view, "sub-A").auth_state == GoogleAuthState::Active
            && gaccount(view, "sub-A").error.is_none()
            && !gcal(view, "sub-A", "cal-main").instances.is_empty()
    });
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances[0].title,
        "Event-1"
    );
    coordinator.shutdown();
    coordinator.join_owner();
}


#[test]
fn google_deselect_during_an_in_flight_answer_does_not_restore_the_calendar() {
    let dir = TestDir::new("gdeselect");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    let gate = Gate::new();
    fake.push_events(
        "cal-main",
        Action::Hold(
            gate.clone(),
            Arc::new(Action::Events(vec![event("late", "Late-answer")])),
        ),
    );
    let events_before = fake.count(|call| matches!(call, Call::Events(_, _)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    wait_until("the events request reached the fake", || {
        fake.count(|call| matches!(call, Call::Events(_, _))) > events_before
    });
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), false)
        .unwrap();
    let view = wait_for(&coordinator, &signal, "deselected in flight", |view| {
        let calendar = gcal(view, "sub-A", "cal-main");
        !calendar.selected && calendar.instances.is_empty()
    });
    assert_eq!(gcal(&view, "sub-A", "cal-main").week, None);

    // The answer of the now stale ticket must not bring the calendar back.
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late answer after deselect", |view| {
        view.version > seen
    });
    let calendar = gcal(&view, "sub-A", "cal-main");
    assert!(!calendar.selected);
    assert!(calendar.instances.is_empty(), "a stale answer must not return a deselected calendar");
    assert_eq!(calendar.week, None);
    assert_eq!(calendar.status, CollectionStatus::NotSelected);
    assert!(view.visible_google_calendars().is_empty());

    // The next cycle re-reads the list but keeps the calendar deselected.
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(600));
    let view = wait_for(&coordinator, &signal, "list after deselect", |view| {
        gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(600))
    });
    assert!(!gcal(&view, "sub-A", "cal-main").selected);
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}


// ---- T-005 return: login orchestration, session checks, binding -----------

#[test]
fn google_login_runs_one_held_worker_and_reports_a_secret_free_receipt() {
    let dir = TestDir::new("glogin");
    let fake = FakeGoogle::new();
    fake.set_calendars(vec![calendar("cal-main", GoogleAccessRole::Owner)]);
    fake.set_events("cal-main", vec![event("e1", "Event-1")]);
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    assert_eq!(coordinator.google_login_view(), GoogleLoginView::default());

    let gate = Gate::new();
    fake.push_auth(Action::Hold(
        gate.clone(),
        Arc::new(Action::Login(tokens("sub-A", "access-1", Some("refresh-1")))),
    ));
    let handle = coordinator.google_login().unwrap();
    assert_eq!(handle.attempt(), coordinator.google_login_view().attempt);
    wait_until("the login worker reached the fake", || {
        fake.count(|call| matches!(call, Call::Login)) == 1
    });
    let login = coordinator.google_login_view();
    assert!(login.in_progress);
    assert!(login.attempt >= 1);
    assert_eq!(login.account, None);
    assert_eq!(login.outcome, None);

    // One sign-in at a time: a second start is refused synchronously (Busy)
    // and leaves the first attempt and its handle untouched.
    assert_eq!(
        coordinator.google_login().unwrap_err(),
        GoogleLoginStartError::Busy
    );
    assert_eq!(fake.count(|call| matches!(call, Call::Login)), 1);
    assert_eq!(coordinator.google_login_view().attempt, login.attempt);
    assert!(coordinator.google_login_view().in_progress);
    assert!(!handle.is_cancelled());
    assert_eq!(handle.attempt(), login.attempt);

    gate.release();
    let view = wait_for(&coordinator, &signal, "login connected", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.calendars.len() == 1)
    });
    let login = coordinator.google_login_view();
    assert!(!login.in_progress);
    assert_eq!(login.outcome, Some(Ok(account("sub-A"))));
    assert_eq!(login.account, None);
    assert_eq!(gaccount(&view, "sub-A").auth_state, GoogleAuthState::Active);
    assert_eq!(gaccount(&view, "sub-A").calendars.len(), 1);
    // The receipt carries no token, sub or calendar content.
    let printed = format!("{login:?}");
    for secret in ["access-1", "refresh-1", "sub-A",
        "client-A.apps.googleusercontent.com"] {
        assert!(!printed.contains(secret), "{secret} leaked in login view: {printed}");
    }
    coordinator.shutdown();
    coordinator.join_owner();
}


#[test]
fn google_cancel_login_sets_cancelled_and_ignores_the_late_tokens() {
    let dir = TestDir::new("gcancel");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();

    let gate = Gate::new();
    fake.push_auth(Action::Hold(
        gate.clone(),
        Arc::new(Action::Login(tokens("sub-A", "access-1", Some("refresh-1")))),
    ));
    coordinator.google_login().unwrap();
    wait_until("the login worker reached the fake", || {
        fake.count(|call| matches!(call, Call::Login)) == 1
    });
    let attempt = coordinator.google_login_view().attempt;
    assert!(coordinator.google_cancel_login(attempt));
    wait_until("login cancelled", || {
        let login = coordinator.google_login_view();
        !login.in_progress && login.outcome == Some(Err(GoogleLoginError::Cancelled))
    });

    // The worker still delivers the tokens; they must not connect the account.
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late tokens processed", |view| {
        view.version > seen
    });
    assert!(view.google_accounts.is_empty());
    let login = coordinator.google_login_view();
    assert!(!login.in_progress);
    assert_eq!(login.outcome, Some(Err(GoogleLoginError::Cancelled)));
    assert_eq!(login.attempt, attempt);

    // Cancelling an old attempt id changes nothing.
    assert!(!coordinator.google_cancel_login(attempt));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(5));
    assert!(coordinator.view().google_accounts.is_empty());

    // The cancelled attempt is gone: a new start gets a fresh id and connects;
    // the delayed cancel command of the old attempt cannot touch it.
    fake.push_auth(Action::Login(tokens("sub-A", "access-2", Some("refresh-2"))));
    let second = coordinator.google_login().unwrap();
    assert_ne!(second.attempt(), attempt);
    let view = wait_for(&coordinator, &signal, "new attempt after cancel", |view| {
        view.google_account(&account("sub-A")).is_some()
    });
    assert_eq!(coordinator.google_login_view().attempt, second.attempt());
    assert_eq!(
        coordinator.google_login_view().outcome,
        Some(Ok(account("sub-A")))
    );
    assert!(view.google_account(&account("sub-A")).is_some());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_zone_change_and_wake_invalidate_a_pending_login_and_cancel_it() {
    let dir = TestDir::new("glogin-stale");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();

    let gate = Gate::new();
    fake.push_auth(Action::Hold(
        gate.clone(),
        Arc::new(Action::Login(tokens("sub-A", "access-1", Some("refresh-1")))),
    ));
    coordinator.google_login().unwrap();
    wait_until("the login worker reached the fake", || {
        fake.count(|call| matches!(call, Call::Login)) == 1
    });
    coordinator.set_zone(Some(next_week_zone())).unwrap();
    wait_until("zone change cancelled the login", || {
        let login = coordinator.google_login_view();
        !login.in_progress && login.outcome == Some(Err(GoogleLoginError::Cancelled))
    });
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late login after zone change", |view| {
        view.version > seen
    });
    assert!(view.google_accounts.is_empty());
    assert_eq!(
        coordinator.google_login_view().outcome,
        Some(Err(GoogleLoginError::Cancelled))
    );

    // Wake cancels a pending sign-in the same way.
    let gate = Gate::new();
    fake.push_auth(Action::Hold(
        gate.clone(),
        Arc::new(Action::Login(tokens("sub-A", "access-2", Some("refresh-2")))),
    ));
    coordinator.google_login().unwrap();
    wait_until("the second login worker reached the fake", || {
        fake.count(|call| matches!(call, Call::Login)) == 2
    });
    coordinator.wake().unwrap();
    wait_until("wake cancelled the login", || {
        let login = coordinator.google_login_view();
        !login.in_progress && login.outcome == Some(Err(GoogleLoginError::Cancelled))
    });
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late login after wake", |view| {
        view.version > seen
    });
    assert!(view.google_accounts.is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_reauth_uses_the_current_session_expected_sub_and_previous_vault_tokens() {
    let dir = TestDir::new("greauth");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    let view = coordinator.view();
    let first_session = gsession(&view, "sub-A");

    // Active account: reauthorize gets the expected sub and NEVER the old
    // refresh token as a fallback (a parallel rotation cannot be excluded).
    fake.push_auth(Action::Login(tokens("sub-A", "access-2", Some("refresh-2"))));
    coordinator.google_reauth(first_session.clone()).unwrap();
    let view = wait_for(&coordinator, &signal, "reauth connected", |view| {
        gaccount(view, "sub-A").session != first_session.generation
    });
    assert_eq!(
        coordinator.google_login_view().outcome,
        Some(Ok(account("sub-A")))
    );
    assert_eq!(
        coordinator.google_login_view().account,
        Some(account("sub-A"))
    );
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| matches!(call, Call::Reauth(_, _)))
            .collect::<Vec<_>>(),
        vec![&Call::Reauth("sub-A".to_owned(), false)],
        "expected_sub only: no old refresh token fallback for reauth"
    );
    assert_eq!(fake.count(|call| matches!(call, Call::Login)), 0);
    let second_session = gsession(&view, "sub-A");

    // After sign-out the same rule holds: expected sub, no fallback token.
    coordinator.google_sign_out(second_session.clone()).unwrap();
    let view = wait_for(&coordinator, &signal, "signed out before reauth", |view| {
        gaccount(view, "sub-A").auth_state == GoogleAuthState::LoginRequired
    });
    let third_session = gsession(&view, "sub-A");
    fake.push_auth(Action::Login(tokens("sub-A", "access-3", Some("refresh-3"))));
    coordinator.google_reauth(third_session).unwrap();
    wait_for(&coordinator, &signal, "reauth after sign out", |view| {
        gaccount(view, "sub-A").auth_state == GoogleAuthState::Active
    });
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| matches!(call, Call::Reauth(_, _)))
            .collect::<Vec<_>>(),
        vec![
            &Call::Reauth("sub-A".to_owned(), false),
            &Call::Reauth("sub-A".to_owned(), false)
        ]
    );

    // The old session is stale for reauthorization too: refused synchronously,
    // without a new attempt and without touching the running account.
    let attempts_before = fake.count(|call| matches!(call, Call::Reauth(_, _)));
    assert_eq!(
        coordinator.google_reauth(first_session).unwrap_err(),
        GoogleLoginStartError::StaleSession
    );
    assert_eq!(
        fake.count(|call| matches!(call, Call::Reauth(_, _))),
        attempts_before
    );
    assert_eq!(fake.count(|call| matches!(call, Call::Login)), 0);
    assert!(coordinator.view().google_account(&account("sub-A")).is_some());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_stale_session_and_target_are_rejected_after_a_same_sub_reconnect() {
    let dir = TestDir::new("gstale-session");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    let view = coordinator.view();
    let old_session = gsession(&view, "sub-A");
    let old_target = gtarget(&view, "sub-A", "cal-main");
    let style_before = view
        .style_for_key(&CalendarCollectionKey::Google(cal_key("sub-A", "cal-main")));

    // Same-sub login again: a new generation, the old session is stale.
    coordinator
        .google_connect(tokens("sub-A", "access-2", Some("refresh-2")))
        .unwrap();
    let view = wait_for(&coordinator, &signal, "reconnected generation", |view| {
        gaccount(view, "sub-A").session != old_session.generation
    });
    let current_session = gsession(&view, "sub-A");
    assert_ne!(current_session.generation, old_session.generation);

    // Old-session account mutations are rejected: disconnect and signs out
    // included, and the style change must not be applied.
    let fresh_style = CalendarStyle::new([9, 9, 9], 8);
    coordinator.google_set_paused(old_session.clone(), true).unwrap();
    coordinator.google_set_interval_minutes(old_session.clone(), 10).unwrap();
    coordinator.google_refresh_now(old_session.clone()).unwrap();
    coordinator.google_set_selected(old_target.clone(), false).unwrap();
    coordinator.google_set_visible(old_target.clone(), false).unwrap();
    coordinator.google_set_style(old_target.clone(), fresh_style).unwrap();
    coordinator.google_disconnect(old_session.clone()).unwrap();
    coordinator.google_sign_out(old_session.clone()).unwrap();
    let view = wait_for(&coordinator, &signal, "stale commands refused", |view| {
        view.notice.as_ref().is_some_and(|notice| notice.text.contains("устарел"))
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.auth_state, GoogleAuthState::Active);
    assert!(!ga.paused);
    assert_eq!(ga.interval_minutes, 5);
    assert_eq!(ga.session, current_session.generation);
    let main = gcal(&view, "sub-A", "cal-main");
    assert!(main.selected);
    assert!(main.visible);
    assert_eq!(
        view.style_for_key(&CalendarCollectionKey::Google(cal_key("sub-A", "cal-main"))),
        style_before
    );
    assert_ne!(style_before, fresh_style);
    assert!(view.google_account(&account("sub-A")).is_some());

    // The current session works.
    coordinator.google_set_paused(current_session.clone(), true).unwrap();
    let view = wait_for(&coordinator, &signal, "current session pauses", |view| {
        gaccount(view, "sub-A").paused
    });
    assert_eq!(gaccount(&view, "sub-A").interval_minutes, 5);
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_client_binding_mismatch_requires_login_without_a_refresh_or_request() {
    let dir = TestDir::new("gbinding");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    let refreshes = fake.count(|call| matches!(call, Call::Refresh(_)));

    fake.push_list(Action::ListErr(GoogleCalendarError::ClientBinding));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "binding mismatch login required", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.auth_state == GoogleAuthState::LoginRequired)
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.error, Some(GoogleAccountError::ReauthRequired));
    assert_eq!(ga.next_refresh_at, None);
    assert_eq!(fake.count(|call| matches!(call, Call::Refresh(_))), refreshes);
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());
    assert!(view.visible_google_calendars().is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_oauth_429_503_retry_after_is_passed_to_the_account_backoff() {
    let dir = TestDir::new("gretryafter");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Unauthorized),
    );
    fake.push_refresh(Action::RefreshErr(GoogleLoginError::TokenEndpointRetry {
        status: 503,
        retry_after: Some(GoogleRetryAfter::Seconds(120)),
    }));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "token endpoint retry-after", |view| {
        gaccount(view, "sub-A").retry_after_until.is_some()
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(
        ga.retry_after_until,
        Some(t0() + Duration::from_secs(420)),
        "the OAuth Retry-After, not just the 1-minute exponent"
    );
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(420)));
    assert_eq!(ga.error, Some(GoogleAccountError::RefreshTemporary));

    // The gate still holds: nothing at 419, the retry at 420 uses the old token.
    let calls = fake.calls().len();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(419));
    assert_eq!(fake.calls().len(), calls);
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(420));
    let view = wait_for(&coordinator, &signal, "retry after oauth retry-after", |view| {
        gaccount(view, "sub-A").retry_after_until.is_none()
            && gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(420))
    });
    assert_eq!(gaccount(&view, "sub-A").error, None);

    // HTTP-date form is honoured too (later than the 60 s exponent).
    let at: DateTime<Utc> = (t0() + Duration::from_secs(720) + Duration::from_secs(90)).into();
    fake.push_events(
        "cal-main",
        Action::EventsErr(GoogleCalendarError::Unauthorized),
    );
    fake.push_refresh(Action::RefreshErr(GoogleLoginError::TokenEndpointRetry {
        status: 429,
        retry_after: Some(GoogleRetryAfter::At(at)),
    }));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(720));
    let view = wait_for(&coordinator, &signal, "oauth retry-after date", |view| {
        gaccount(view, "sub-A").retry_after_until == Some(t0() + Duration::from_secs(810))
    });
    assert_eq!(
        gaccount(&view, "sub-A").next_refresh_at,
        Some(t0() + Duration::from_secs(810))
    );
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_late_401_after_deselect_does_not_refresh_or_require_login() {
    let dir = TestDir::new("glate401");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    let refreshes = fake.count(|call| matches!(call, Call::Refresh(_)));

    let gate = Gate::new();
    fake.push_events(
        "cal-main",
        Action::Hold(
            gate.clone(),
            Arc::new(Action::EventsErr(GoogleCalendarError::Unauthorized)),
        ),
    );
    let events_before = fake.count(|call| matches!(call, Call::Events(_, _)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    wait_until("the 401 events request reached the fake", || {
        fake.count(|call| matches!(call, Call::Events(_, _))) > events_before
    });
    coordinator
        .google_set_selected(gtarget(&coordinator.view(), "sub-A", "cal-main"), false)
        .unwrap();
    wait_for(&coordinator, &signal, "deselected while 401 in flight", |view| {
        !gcal(view, "sub-A", "cal-main").selected
    });
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late 401 processed", |view| {
        view.version > seen
    });
    assert_eq!(
        fake.count(|call| matches!(call, Call::Refresh(_))),
        refreshes,
        "a stale 401 must not start a token refresh"
    );
    let ga = gaccount(&view, "sub-A");
    assert_eq!(ga.auth_state, GoogleAuthState::Active);
    assert!(ga.error.is_none());
    assert!(!coordinator.google_login_view().in_progress);
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());
    assert!(view.visible_google_calendars().is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_disconnect_and_sign_out_cancel_a_pending_reauth() {
    let dir = TestDir::new("greauth-cancel");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    // Sign-out while a reauthorization is pending cancels it.
    let view = coordinator.view();
    let session = gsession(&view, "sub-A");
    let gate = Gate::new();
    fake.push_auth(Action::Hold(
        gate.clone(),
        Arc::new(Action::Login(tokens("sub-A", "access-2", Some("refresh-2")))),
    ));
    coordinator.google_reauth(session.clone()).unwrap();
    wait_until("reauth reached the fake", || {
        fake.count(|call| matches!(call, Call::Reauth(_, _))) == 1
    });
    coordinator.google_sign_out(session.clone()).unwrap();
    wait_until("sign out cancelled the reauth", || {
        !coordinator.google_login_view().in_progress
            && coordinator.google_login_view().outcome
                == Some(Err(GoogleLoginError::Cancelled))
    });
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late reauth after sign out", |view| {
        view.version > seen
    });
    assert_eq!(
        gaccount(&view, "sub-A").auth_state,
        GoogleAuthState::LoginRequired,
        "a cancelled reauth must not re-activate the account"
    );
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());

    // Reconnect, then disconnect while another reauthorization is pending.
    coordinator
        .google_connect(tokens("sub-A", "access-3", Some("refresh-3")))
        .unwrap();
    let view = wait_for(&coordinator, &signal, "connected again", |view| {
        gaccount(view, "sub-A").auth_state == GoogleAuthState::Active
    });
    let session = gsession(&view, "sub-A");
    let gate = Gate::new();
    fake.push_auth(Action::Hold(
        gate.clone(),
        Arc::new(Action::Login(tokens("sub-A", "access-4", Some("refresh-4")))),
    ));
    coordinator.google_reauth(session.clone()).unwrap();
    wait_until("second reauth reached the fake", || {
        fake.count(|call| matches!(call, Call::Reauth(_, _))) == 2
    });
    coordinator.google_disconnect(session).unwrap();
    wait_for(&coordinator, &signal, "disconnected", |view| {
        view.google_accounts.is_empty()
    });
    wait_until("disconnect cancelled the reauth", || {
        !coordinator.google_login_view().in_progress
    });
    let seen = coordinator.view().version;
    gate.release();
    let view = wait_for(&coordinator, &signal, "late reauth after disconnect", |view| {
        view.version > seen
    });
    assert!(
        view.google_accounts.is_empty(),
        "a cancelled reauth must not reconnect a disconnected account"
    );
    coordinator.shutdown();
    coordinator.join_owner();
}


#[test]
fn google_events_client_binding_mismatch_requires_login_without_refresh() {
    let dir = TestDir::new("gbinding-events");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    let refreshes = fake.count(|call| matches!(call, Call::Refresh(_)));

    fake.push_events("cal-main", Action::EventsErr(GoogleCalendarError::ClientBinding));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "events binding mismatch", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.auth_state == GoogleAuthState::LoginRequired)
    });
    assert_eq!(gaccount(&view, "sub-A").error, Some(GoogleAccountError::ReauthRequired));
    assert_eq!(
        fake.count(|call| matches!(call, Call::Refresh(_))),
        refreshes,
        "a client binding mismatch is not an access-token 401"
    );
    assert!(gcal(&view, "sub-A", "cal-main").instances.is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_shutdown_cancels_a_pending_login_and_late_tokens_are_ignored() {
    let dir = TestDir::new("glogin-shutdown");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();

    let gate = Gate::new();
    fake.push_auth(Action::Hold(
        gate.clone(),
        Arc::new(Action::Login(tokens("sub-A", "access-1", Some("refresh-1")))),
    ));
    coordinator.google_login().unwrap();
    wait_until("the login worker reached the fake", || {
        fake.count(|call| matches!(call, Call::Login)) == 1
    });
    coordinator.shutdown();
    coordinator.join_owner();
    let login = coordinator.google_login_view();
    assert!(!login.in_progress);
    assert_eq!(login.outcome, Some(Err(GoogleLoginError::Cancelled)));

    gate.release();
    thread::sleep(Duration::from_millis(60));
    assert!(
        coordinator.view().google_accounts.is_empty(),
        "a late login result after shutdown must not connect"
    );
}


#[test]
fn google_login_failure_is_a_secret_free_receipt_and_connects_nothing() {
    let dir = TestDir::new("glogin-fail");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.push_auth(Action::LoginErr(GoogleLoginError::AccessDenied));
    coordinator.google_login().unwrap();
    wait_until("login failed", || {
        let login = coordinator.google_login_view();
        !login.in_progress && login.outcome == Some(Err(GoogleLoginError::AccessDenied))
    });
    let login = coordinator.google_login_view();
    assert!(login.attempt >= 1);
    assert_eq!(login.account, None);
    assert!(coordinator.view().google_accounts.is_empty());
    assert!(format!("{login:?}").len() < 200);
    coordinator.shutdown();
    coordinator.join_owner();
}


#[test]
fn google_login_handle_cancels_synchronously_before_the_owner_accepts_it() {
    let dir = TestDir::new("ghandle-early");
    let fake = FakeGoogle::new();
    let manual = ManualClock::new(t0());
    let clock = BlockingClock::new(manual.clone());
    let signal = Signal::new();
    let coordinator = start_google_with_clock(&dir.vault_path(), &fake, clock.clone(), &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    wait_until("zone bound", || coordinator.view().zone.is_some());

    // Block the owner inside its next clock sample so the start command
    // cannot be accepted before the cancel.
    clock.arm();
    coordinator.tick().unwrap();
    wait_until("owner blocked in its clock sample", || clock.is_entered());

    let handle = coordinator.google_login().unwrap();
    let attempt = handle.attempt();
    assert_eq!(coordinator.google_login_view().attempt, attempt);

    // No publication wait: the returned handle cancels synchronously.
    handle.cancel();
    assert!(handle.is_cancelled());
    let login = coordinator.google_login_view();
    assert!(!login.in_progress);
    assert_eq!(login.outcome, Some(Err(GoogleLoginError::Cancelled)));
    assert_eq!(login.attempt, attempt);

    let seen = coordinator.view().version;
    clock.release();
    wait_for(&coordinator, &signal, "start command seen after cancel", |view| {
        view.version > seen
    });
    assert_eq!(
        fake.count(|call| matches!(call, Call::Login)),
        0,
        "the flag is checked before any worker starts"
    );
    assert!(coordinator.view().google_accounts.is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_login_handle_cancel_works_with_a_full_mailbox() {
    let dir = TestDir::new("ghandle-full");
    let fake = FakeGoogle::new();
    let manual = ManualClock::new(t0());
    let clock = BlockingClock::new(manual.clone());
    let signal = Signal::new();
    let coordinator = start_google_with_clock(&dir.vault_path(), &fake, clock.clone(), &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    wait_until("zone bound", || coordinator.view().zone.is_some());

    clock.arm();
    coordinator.tick().unwrap();
    wait_until("owner blocked in its clock sample", || clock.is_entered());

    let handle = coordinator.google_login().unwrap();
    // Fill the bounded mailbox so a cancel queued as a command would be
    // refused; the handle's shared flag works without any mailbox room.
    let mut full = false;
    for _ in 0..(EVENT_QUEUE_CAPACITY + 8) {
        if coordinator.tick().is_err() {
            full = true;
            break;
        }
    }
    assert!(full, "the bounded mailbox must be full");

    handle.cancel();
    let login = coordinator.google_login_view();
    assert!(!login.in_progress);
    assert_eq!(login.outcome, Some(Err(GoogleLoginError::Cancelled)));
    assert_eq!(login.attempt, handle.attempt());

    // The cancellation freed the reservation: the next start is refused by
    // the full mailbox (Full), not by Busy, and leaves nothing in progress.
    assert_eq!(
        coordinator.google_login().unwrap_err(),
        GoogleLoginStartError::Full
    );
    assert!(!coordinator.google_login_view().in_progress);

    let seen = coordinator.view().version;
    clock.release();
    let view = wait_for(&coordinator, &signal, "queue drained", |view| {
        view.version > seen
    });
    assert_eq!(
        fake.count(|call| matches!(call, Call::Login)),
        0,
        "a cancelled start never spawns a worker"
    );
    assert!(view.google_accounts.is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn google_unavailable_settings_keep_tokens_and_snapshots_and_recover_after_restart() {
    let dir = TestDir::new("gconfig");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    coordinator.shutdown();
    coordinator.join_owner();

    // Restart with the settings unavailable: the error is not a proven client
    // id mismatch, so the still-valid tokens and snapshots must survive.
    clock.set(t0() + Duration::from_secs(120));
    fake.push_list(Action::ListErr(GoogleCalendarError::ConfigurationUnavailable));
    let restarted = start_google(&dir.vault_path(), &fake, &clock, &signal);
    restarted.set_zone(Some(current_zone())).unwrap();
    let view = wait_for(&restarted, &signal, "settings unavailable status", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.error
                == Some(GoogleAccountError::Calendar(
                    GoogleCalendarError::ConfigurationUnavailable,
                ))
        })
    });
    let ga = gaccount(&view, "sub-A");
    assert_eq!(
        ga.auth_state,
        GoogleAuthState::Active,
        "settings unavailability must not destroy the tokens"
    );
    assert_eq!(ga.next_refresh_at, Some(t0() + Duration::from_secs(420)));
    assert_eq!(ga.last_full_success, Some(t0()));
    assert_eq!(
        gcal(&view, "sub-A", "cal-main").instances.len(),
        1,
        "the local snapshot is not erased"
    );
    assert_eq!(gcal(&view, "sub-A", "cal-main").instances[0].title, "Event-1");
    assert_eq!(gcal(&view, "sub-A", "cal-main").last_success_at, Some(t0()));
    assert_eq!(view.visible_google_calendars().len(), 1);
    assert_eq!(fake.count(|call| matches!(call, Call::Refresh(_))), 0);

    // Settings are back: the ordinary retry reuses the stored token.
    let events_before = fake.count(
        |call| matches!(call, Call::Events(access, _) if access == "access-1"),
    );
    tick_at(&restarted, &signal, &clock, t0() + Duration::from_secs(420));
    let view = wait_for(&restarted, &signal, "recovered after settings restored", |view| {
        gaccount(view, "sub-A").error.is_none()
            && gaccount(view, "sub-A").last_full_success == Some(t0() + Duration::from_secs(420))
    });
    assert_eq!(
        fake.count(|call| matches!(call, Call::Events(access, _) if access == "access-1")),
        events_before + 1,
        "the restored retry used the stored access token"
    );
    assert_eq!(view.visible_google_calendars().len(), 1);
    restarted.shutdown();
    restarted.join_owner();
}

// ---- T-006: one atomic appearance receipt and generation-bound Google rows --

#[test]
fn google_appearance_is_one_atomic_receipt_and_a_stale_generation_is_discarded() {
    let dir = TestDir::new("gappearance");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);

    let view = coordinator.view();
    let session = gsession(&view, "sub-A");
    let old_target = gtarget(&view, "sub-A", "cal-main");
    let key = CalendarCollectionKey::Google(cal_key("sub-A", "cal-main"));
    assert_eq!(view.style_for_key(&key), CalendarStyle::default());

    // The draft holds a Google row for every calendar (hidden too), tied to
    // the live generation + stable key.
    let mut draft = CalendarAppearanceDraft::from_view(&view);
    assert_eq!(draft.google_collections.len(), gaccount(&view, "sub-A").calendars.len());
    assert!(draft.collections.is_empty());
    draft.appearance = CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside };
    {
        let account = gaccount(&view, "sub-A");
        let calendar = gcal(&view, "sub-A", "cal-main");
        let row = draft.google_row_mut(account, calendar).expect("google draft row");
        row.visible = false;
        row.style = CalendarStyle::new([1, 2, 3], 7);
    }
    let update = draft.build_update(&view);
    assert_eq!(update.appearance.gap, 8);
    assert!(update.collections.is_empty());
    assert_eq!(update.google_collections.len(), 1);
    assert_eq!(update.google_collections[0].target, old_target);
    assert!(!update.matches_view(&view));

    // Same-sub reconnect: a new generation. The old draft neither previews
    // nor builds an update against the new view, and reconciliation drops it.
    coordinator
        .google_connect(tokens("sub-A", "access-2", Some("refresh-2")))
        .unwrap();
    let view2 = wait_for(&coordinator, &signal, "reconnected generation", |view| {
        gaccount(view, "sub-A").session != session.generation
    });
    let new_target = gtarget(&view2, "sub-A", "cal-main");
    assert_ne!(new_target.session.generation, old_target.session.generation);
    assert!(draft.build_update(&view2).google_collections.is_empty());
    let preview = view2.with_appearance_draft(&draft);
    assert!(gcal(&preview, "sub-A", "cal-main").visible);
    assert_eq!(preview.style_for_key(&key), CalendarStyle::default());
    let mut stale = draft.clone();
    assert!(stale.reconcile_with_view(&view2));
    assert!(stale.build_update(&view2).google_collections.is_empty());
    assert_eq!(stale.google_collections.len(), gaccount(&view2, "sub-A").calendars.len());
    for account in &view2.google_accounts {
        for calendar in &account.calendars {
            assert!(stale.google_row(account, calendar).is_some());
        }
    }

    // The current generation saves gap + visibility + style in ONE update and
    // only this exact request id confirms it.
    let mut current = CalendarAppearanceDraft::from_view(&view2);
    current.appearance = CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside };
    {
        let account = gaccount(&view2, "sub-A");
        let calendar = gcal(&view2, "sub-A", "cal-main");
        let row = current.google_row_mut(account, calendar).expect("google draft row");
        row.visible = false;
        row.style = CalendarStyle::new([1, 2, 3], 7);
    }
    let mut update2 = current.build_update(&view2);
    assert_eq!(update2.google_collections.len(), 1);
    update2.request = next_appearance_request();
    coordinator.set_appearance(update2.clone()).unwrap();
    let after = wait_for(&coordinator, &signal, "google appearance receipt", |view| {
        view.appearance_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.request == update2.request)
    });
    assert_eq!(after.appearance_receipt.as_ref().unwrap().outcome, Ok(()));
    assert!(update2.matches_view(&after));
    assert_eq!(after.appearance.gap, 8);
    assert_eq!(after.appearance.weekdays, WeekdaysPlacement::Outside);
    assert!(!gcal(&after, "sub-A", "cal-main").visible);
    assert_eq!(after.style_for_key(&key), CalendarStyle::new([1, 2, 3], 7));
    assert!(gcal(&after, "sub-A", "cal-main").selected, "visibility is not subscription");

    // A batch that mixes a current target with a stale one is refused WHOLE:
    // the valid part is not separately saved and the previous state stays.
    let stale_batch = AppearanceUpdate {
        request: next_appearance_request(),
        appearance: CalendarAppearance { gap: 4, weekdays: WeekdaysPlacement::Inside },
        collections: Vec::new(),
        google_collections: vec![
            GoogleAppearanceUpdate {
                target: new_target.clone(),
                visible: true,
                style: CalendarStyle::new([9, 9, 9], 8),
            },
            GoogleAppearanceUpdate {
                target: old_target.clone(),
                visible: true,
                style: CalendarStyle::new([8, 8, 8], 8),
            },
        ],
    };
    coordinator.set_appearance(stale_batch.clone()).unwrap();
    let refused = wait_for(&coordinator, &signal, "stale google batch refused", |view| {
        view.appearance_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.request == stale_batch.request)
    });
    assert!(refused.appearance_receipt.as_ref().unwrap().outcome.is_err());
    assert_eq!(refused.appearance, after.appearance);
    assert_eq!(refused.style_for_key(&key), CalendarStyle::new([1, 2, 3], 7));
    assert!(!gcal(&refused, "sub-A", "cal-main").visible);
    assert!(refused
        .notice
        .as_ref()
        .is_some_and(|notice| notice.text.contains("устарел")));

    coordinator.shutdown();
    coordinator.join_owner();

    // Restart from disk: the atomic mixed save is durable, the session
    // generation is not. The same durable Google calendar key is found.
    let reopened = CalendarVault::open(&dir.vault_path(), Arc::new(NoTransport)).unwrap();
    assert_eq!(reopened.appearance().gap, 8);
    assert_eq!(reopened.appearance().weekdays, WeekdaysPlacement::Outside);
    assert_eq!(
        reopened.google_style(&cal_key("sub-A", "cal-main")),
        Some(CalendarStyle::new([1, 2, 3], 7))
    );
    assert!(!reopened.google_calendar(&cal_key("sub-A", "cal-main")).unwrap().visible);
    assert!(reopened.google_calendar(&cal_key("sub-A", "cal-main")).unwrap().selected);
}

// ---- T-006 review: RotationPending is not a revocation --------------------

#[test]
fn google_rotation_pending_keeps_the_accepted_copy_visible_and_access_loss_hides_it() {
    let dir = TestDir::new("gpending-visible");
    let fake = FakeGoogle::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_google(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator, &signal, &fake);
    let project_real = |view: &CalendarView| {
        crate::calendar_sync::projection::project(
            view,
            view.zone.as_ref().expect("verified zone"),
            0,
            |profile, collection| view.style_for(profile, collection).into(),
        )
        .expect("projection of the coordinator view")
    };

    // A 401 starts the one shared token refresh. Hold the worker: the account
    // is RotationPending and the already accepted snapshot copy stays visible.
    let gate = Gate::new();
    fake.push_events("cal-main", Action::EventsErr(GoogleCalendarError::Unauthorized));
    fake.push_refresh(Action::Hold(
        gate.clone(),
        Arc::new(Action::Refresh(tokens("sub-A", "access-2", Some("refresh-2")))),
    ));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let held = wait_for(&coordinator, &signal, "held pending refresh", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.auth_state == GoogleAuthState::RotationPending && account.in_flight
        })
    });
    let held_account = gaccount(&held, "sub-A");
    assert_eq!(held_account.auth_state, GoogleAuthState::RotationPending);
    assert!(held_account.in_flight);
    let held_main = gcal(&held, "sub-A", "cal-main");
    assert_eq!(held_main.status, CollectionStatus::InFlight);
    assert_eq!(held_main.week, Some(*current_zone().calendar_week()));
    assert_eq!(held_main.instances.len(), 1, "the copy must stay during a held refresh");
    assert_eq!(held.visible_google_calendars().len(), 1);
    let held_projection = project_real(&held);
    assert_eq!(held_projection.layers.len(), 1);
    assert_eq!(held_projection.instances.len(), 1);
    assert_eq!(held_projection.instances[0].event.title, "Event-1");

    // Let the held refresh finish (the retry reads the same accepted event).
    gate.release();
    let active = wait_for(&coordinator, &signal, "held refresh completed", |view| {
        gaccount(view, "sub-A").auth_state == GoogleAuthState::Active
            && gaccount(view, "sub-A").error.is_none()
            && gcal(view, "sub-A", "cal-main").status == CollectionStatus::Ready
    });
    assert_eq!(active.visible_google_calendars().len(), 1);

    // An interrupted refresh (lost answer) leaves the durable RotationPending
    // marker. It is still not a revocation: the copy stays admissible and the
    // calendar reports Failed instead of Unauthorized.
    fake.push_events("cal-main", Action::EventsErr(GoogleCalendarError::Unauthorized));
    fake.push_refresh(Action::RefreshErr(GoogleLoginError::Transport(GoogleHttpError::Timeout)));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(600));
    let lost = wait_for(&coordinator, &signal, "lost refresh result", |view| {
        view.google_account(&account("sub-A")).is_some_and(|account| {
            account.auth_state == GoogleAuthState::RotationPending
                && account.error == Some(GoogleAccountError::RefreshResultLost)
        })
    });
    let lost_main = gcal(&lost, "sub-A", "cal-main");
    assert_eq!(lost_main.status, CollectionStatus::Failed);
    assert_eq!(lost_main.week, Some(*current_zone().calendar_week()));
    assert_eq!(lost_main.instances.len(), 1, "the accepted copy must stay after a lost result");
    assert_eq!(lost.visible_google_calendars().len(), 1);
    let lost_projection = project_real(&lost);
    assert_eq!(lost_projection.layers.len(), 1);
    assert_eq!(lost_projection.instances.len(), 1);

    // Explicit sign-out / login-required is a revocation: nothing is visible.
    coordinator.google_sign_out(gsession(&lost, "sub-A")).unwrap();
    let signed_out = wait_for(&coordinator, &signal, "login required hides the google ring", |view| {
        view.google_account(&account("sub-A"))
            .is_some_and(|account| account.auth_state == GoogleAuthState::LoginRequired)
    });
    assert!(signed_out.visible_google_calendars().is_empty());
    assert!(project_real(&signed_out).layers.is_empty());
    coordinator.shutdown();
    coordinator.join_owner();

    // A confirmed access loss (403 AccessLost) also removes the copy from the
    // real view: the one admission filter yields no calendar and no layer.
    let dir2 = TestDir::new("gpending-revoked");
    let fake2 = FakeGoogle::new();
    let clock2 = ManualClock::new(t0());
    let signal2 = Signal::new();
    let coordinator2 = start_google(&dir2.vault_path(), &fake2, &clock2, &signal2);
    coordinator2.set_zone(Some(current_zone())).unwrap();
    connected_with_event(&coordinator2, &signal2, &fake2);
    fake2.push_events("cal-main", Action::EventsErr(GoogleCalendarError::AccessLost));
    tick_at(&coordinator2, &signal2, &clock2, t0() + Duration::from_secs(300));
    let revoked = wait_for(&coordinator2, &signal2, "access lost hides the copy", |view| {
        let main = gcal(view, "sub-A", "cal-main");
        main.instances.is_empty() && main.week.is_none()
    });
    assert!(revoked.visible_google_calendars().is_empty());
    let revoked_projection = crate::calendar_sync::projection::project(
        &revoked,
        revoked.zone.as_ref().expect("verified zone"),
        0,
        |profile, collection| revoked.style_for(profile, collection).into(),
    )
    .expect("projection after access loss");
    assert!(revoked_projection.layers.is_empty());
    coordinator2.shutdown();
    coordinator2.join_owner();
}
