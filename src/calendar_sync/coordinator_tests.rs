//! Coordinator tests: local fixtures, a scripted Transport and a manual clock.
//! No network, no real accounts, no timers that wait for minutes.

use super::coordinator::*;
use super::zone::{
    CalendarZone, CalendarZoneCache, WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable,
};
use super::vault::{CalendarVault, ProfileKey};
use super::*;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use url::Url;
use w_clock::schedule::Date as ScheduleDate;
use w_clock::schedule::ScheduleList;
use w_clock_calendar::{
    CalendarCollection, CalendarError, CalendarEvent, CalendarQueryResult, CalendarWeek,
    Credentials, DavMethod, HttpRequest, HttpResponse, ProfileId, RetryAfter, Transport,
    TransportError, YandexDiscovery,
};

pub(super) const ALICE: &str = "alice@example.test";
const BOB: &str = "bob@example.test";
pub(super) const PASSWORD: &str = "fake-application-password-not-a-real-secret";
const ALICE_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/alice%40example.test/";
const ALICE_HOME: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/";
pub(super) const ALICE_MAIN: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/main/";
const ALICE_WORK: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/work/";
const BOB_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/bob%40example.test/";
const BOB_HOME: &str = "https://caldav.yandex.ru/calendars/bob%40example.test/";
const BOB_MAIN: &str = "https://caldav.yandex.ru/calendars/bob%40example.test/main/";
const BASE: &str = "https://caldav.yandex.ru/";

const T0: SystemTime = UNIX_EPOCH;

fn now(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn t0() -> SystemTime {
    now(1_700_000_000)
}

// ---- temporary directory ------------------------------------------------

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "w-clock-calendar-coordinator-{}-{label}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn vault_path(&self) -> PathBuf {
        self.path.join(VAULT_FILE_NAME)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---- manual clock and view notification ---------------------------------

struct ManualClock {
    now: Mutex<SystemTime>,
}

impl ManualClock {
    fn new(t: SystemTime) -> Arc<Self> {
        Arc::new(Self { now: Mutex::new(t) })
    }

    fn set(&self, t: SystemTime) {
        *self.now.lock().unwrap() = t;
    }
}

impl CalendarClock for ManualClock {
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap()
    }
}

struct Signal {
    state: Mutex<u64>,
    cv: Condvar,
}

impl Signal {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(0),
            cv: Condvar::new(),
        })
    }

    fn notify(&self, version: u64) {
        *self.state.lock().unwrap() = version;
        self.cv.notify_all();
    }
}

fn wait_for<F>(coordinator: &CalendarCoordinator, signal: &Signal, label: &str, predicate: F) -> Arc<CalendarView>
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
                panic!("timeout waiting for {label}: {view:?}");
            }
            let _ = signal
                .cv
                .wait_timeout_while(guard, left, |state| *state <= seen)
                .unwrap();
        }
    }
}

/// Move the manual clock and let the owner notice. Waits until a view sampled
/// at the new time was published.
fn tick_at(coordinator: &CalendarCoordinator, signal: &Signal, clock: &ManualClock, t: SystemTime) {
    let before = coordinator.view().version;
    clock.set(t);
    coordinator.tick().unwrap();
    wait_for(coordinator, signal, "tick view", |view| {
        view.version > before && view.sampled_at >= t
    });
}

// ---- zone fixtures -------------------------------------------------------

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

fn current_zone() -> CalendarZone {
    moscow_zone(monday_2026_12_28(), false)
}

// ---- scripted Transport -------------------------------------------------

#[derive(Clone)]
enum Reply {
    /// Default successful answer for this target (discovery fixture or events map).
    Default,
    /// A successful REPORT answer with exactly these event titles.
    Events(Vec<String>),
    Status(u16),
    StatusRetry(u16, RetryAfter),
    Timeout,
    /// Block a worker inside the transport until the gate is released, then reply.
    Hold(Arc<Gate>, Box<Reply>),
}

struct Gate {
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

#[derive(Clone, Debug)]
struct Record {
    user: String,
    method: DavMethod,
    key: String,
}

struct FakeState {
    replies: HashMap<String, VecDeque<Reply>>,
    events: HashMap<String, Vec<String>>,
    /// Local Monday date of the week the fixture events belong to (YYYYMMDD).
    day: String,
    requests: Vec<Record>,
}

pub(super) struct FakeDav {
    state: Mutex<FakeState>,
    auth: HashMap<String, &'static str>,
}

impl FakeDav {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeState {
                replies: HashMap::new(),
                events: HashMap::new(),
                day: "20261228".to_owned(),
                requests: Vec::new(),
            }),
            auth: HashMap::from([
                (basic_auth(ALICE, PASSWORD), ALICE),
                (basic_auth(BOB, PASSWORD), BOB),
            ]),
        })
    }

    fn queue(&self, key: &str, reply: Reply) {
        self.state
            .lock()
            .unwrap()
            .replies
            .entry(key.to_owned())
            .or_default()
            .push_back(reply);
    }

    fn queue_report(&self, href: &str, reply: Reply) {
        self.queue(href, reply);
    }

    fn queue_root(&self, user: &str, reply: Reply) {
        self.queue(&format!("{user}:root"), reply);
    }

    fn queue_principal(&self, user: &str, reply: Reply) {
        self.queue(&format!("{user}:principal"), reply);
    }

    fn queue_home(&self, user: &str, reply: Reply) {
        self.queue(&format!("{user}:home"), reply);
    }

    fn set_event_day(&self, day: &str) {
        self.state.lock().unwrap().day = day.to_owned();
    }

    pub(super) fn set_events(&self, href: &str, titles: &[&str]) {
        self.state.lock().unwrap().events.insert(
            href.to_owned(),
            titles.iter().map(|t| (*t).to_owned()).collect(),
        );
    }

    fn requests(&self) -> Vec<Record> {
        self.state.lock().unwrap().requests.clone()
    }

    pub(super) fn report_count(&self, href: &str) -> usize {
        self.requests()
            .iter()
            .filter(|record| record.method == DavMethod::Report && record.key == href)
            .count()
    }

    pub(super) fn total_requests(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    fn requests_of(&self, user: &str) -> usize {
        self.requests().iter().filter(|r| r.user == user).count()
    }

    fn wait_requests(&self, label: &str, predicate: impl Fn(&FakeState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if predicate(&self.state.lock().unwrap()) {
                return;
            }
            if Instant::now() >= deadline {
                panic!("timeout waiting for transport: {label}");
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_report_count(&self, href: &str, count: usize) {
        let href_owned = href.to_owned();
        self.wait_requests("report count", move |state| {
            state
                .requests
                .iter()
                .filter(|r| r.method == DavMethod::Report && r.key == href_owned)
                .count()
                >= count
        });
    }

    fn respond(
        &self,
        user: &str,
        url: &str,
        method: DavMethod,
        reply: Option<Reply>,
    ) -> Result<HttpResponse, TransportError> {
        let mut next = reply.unwrap_or(Reply::Default);
        loop {
            match next {
                Reply::Hold(gate, inner) => {
                    gate.wait();
                    next = *inner;
                }
                other => {
                    next = other;
                    break;
                }
            }
        }
        match next {
            Reply::Timeout => Err(TransportError::Timeout),
            Reply::Status(code) => Ok(HttpResponse::new(code, Vec::new())),
            Reply::StatusRetry(code, retry) => {
                Ok(HttpResponse::new(code, Vec::new()).with_retry_after(retry))
            }
            Reply::Events(titles) => {
                let day = self.state.lock().unwrap().day.clone();
                Ok(HttpResponse::new(207, report_body(url, &titles, &day)))
            }
            Reply::Default => {
                if method == DavMethod::Report {
                    let state = self.state.lock().unwrap();
                    let titles = state.events.get(url).cloned().unwrap_or_default();
                    let day = state.day.clone();
                    drop(state);
                    Ok(HttpResponse::new(207, report_body(url, &titles, &day)))
                } else {
                    let body = match discovery_step(user, url) {
                        DiscoveryStep::Root => principal_body(user),
                        DiscoveryStep::Principal => home_set_body(user),
                        DiscoveryStep::Home => calendars_body(user),
                    };
                    Ok(HttpResponse::new(207, body))
                }
            }
            Reply::Hold(..) => unreachable!(),
        }
    }
}

impl Transport for FakeDav {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let auth = request.header("authorization").unwrap_or("");
        let Some(user) = self.auth.get(auth).copied() else {
            return Ok(HttpResponse::new(401, Vec::new()));
        };
        let method = request.method();
        let url = request.url().as_str().to_owned();
        let key = if method == DavMethod::Report {
            url.clone()
        } else {
            match discovery_step(user, &url) {
                DiscoveryStep::Root => format!("{user}:root"),
                DiscoveryStep::Principal => format!("{user}:principal"),
                DiscoveryStep::Home => format!("{user}:home"),
            }
        };
        let reply = {
            let mut state = self.state.lock().unwrap();
            state.requests.push(Record {
                user: user.to_owned(),
                method,
                key: key.clone(),
            });
            state
                .replies
                .get_mut(&key)
                .and_then(|queue| queue.pop_front())
        };
        self.respond(user, &url, method, reply)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiscoveryStep {
    Root,
    Principal,
    Home,
}

fn discovery_step(user: &str, url: &str) -> DiscoveryStep {
    if url == BASE {
        DiscoveryStep::Root
    } else if url == principal_url(user) {
        DiscoveryStep::Principal
    } else {
        DiscoveryStep::Home
    }
}

fn principal_url(user: &str) -> &'static str {
    match user {
        ALICE => ALICE_PRINCIPAL,
        BOB => BOB_PRINCIPAL,
        _ => ALICE_PRINCIPAL,
    }
}

fn home_url(user: &str) -> &'static str {
    match user {
        ALICE => ALICE_HOME,
        BOB => BOB_HOME,
        _ => ALICE_HOME,
    }
}

fn calendars_of(user: &str) -> Vec<(&'static str, &'static str)> {
    match user {
        ALICE => vec![(ALICE_MAIN, "Main"), (ALICE_WORK, "Work")],
        BOB => vec![(BOB_MAIN, "Bob main")],
        _ => Vec::new(),
    }
}

// ---- XML fixtures --------------------------------------------------------

fn multistatus(inner: &str) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">{inner}</d:multistatus>"
    )
    .into_bytes()
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn relative_path(href: &str) -> String {
    href.trim_start_matches("https://caldav.yandex.ru").to_owned()
}

fn principal_body(user: &str) -> Vec<u8> {
    let principal = relative_path(principal_url(user));
    multistatus(&format!(
        "<d:response><d:href>/</d:href><d:propstat><d:prop><d:current-user-principal><d:href>{principal}</d:href></d:current-user-principal></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    ))
}

fn home_set_body(user: &str) -> Vec<u8> {
    let principal = relative_path(principal_url(user));
    let home = relative_path(home_url(user));
    multistatus(&format!(
        "<d:response><d:href>{principal}</d:href><d:propstat><d:prop><c:calendar-home-set><d:href>{home}</d:href></c:calendar-home-set></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
    ))
}

fn calendars_body(user: &str) -> Vec<u8> {
    let mut inner = String::new();
    for (href, name) in calendars_of(user) {
        let path = relative_path(href);
        inner.push_str(&format!(
            "<d:response><d:href>{path}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype><d:displayname>{name}</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
        ));
    }
    multistatus(&inner)
}

fn report_body(href: &str, titles: &[String], day: &str) -> Vec<u8> {
    let mut inner = String::new();
    for (index, title) in titles.iter().enumerate() {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:uid-{index}-{title}\r\nDTSTART:{day}T090000Z\r\nDTEND:{day}T100000Z\r\nSUMMARY:{title}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let event_href = format!("{href}event-{index}.ics");
        inner.push_str(&format!(
            "<d:response><d:href>{}</d:href><d:propstat><d:prop><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
            xml_escape(&relative_path(&event_href)),
            xml_escape(&ics)
        ));
    }
    multistatus(&inner)
}

// ---- base64 for the fake authorization header ---------------------------

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn basic_auth(user: &str, password: &str) -> String {
    format!("Basic {}", base64(format!("{user}:{password}").as_bytes()))
}

// ---- coordinator setup helpers ------------------------------------------

pub(super) fn creds(user: &str) -> Credentials {
    Credentials::new(user, PASSWORD).unwrap()
}

fn alice_key() -> ProfileKey {
    ProfileKey::yandex(ALICE)
}

fn start_coordinator(
    path: &Path,
    fake: &Arc<FakeDav>,
    clock: &Arc<ManualClock>,
    signal: &Arc<Signal>,
) -> CalendarCoordinator {
    let vault = CalendarVault::open(path, fake.clone()).unwrap();
    let signal_for_notify = signal.clone();
    let notify: ViewNotify = Arc::new(move |version| signal_for_notify.notify(version));
    CalendarCoordinator::start_with(
        vault,
        CoordinatorConfig {
            clock: clock.clone(),
            notify: Some(notify),
            google: None,
        },
    )
}

pub(super) fn url(value: &str) -> Url {
    Url::parse(value).unwrap()
}

fn alice_id(view: &CalendarView) -> ProfileId {
    view.profiles
        .iter()
        .find(|profile| profile.key.login() == ALICE)
        .and_then(|profile| profile.profile)
        .expect("alice profile in view")
}

fn bob_id(view: &CalendarView) -> ProfileId {
    view.profiles
        .iter()
        .find(|profile| profile.key.login() == BOB)
        .and_then(|profile| profile.profile)
        .expect("bob profile in view")
}

fn collection<'a>(view: &'a CalendarView, profile: ProfileId, href: &str) -> &'a CollectionView {
    view.profile(profile)
        .expect("profile")
        .collection(&url(href))
        .expect("collection")
}

/// Log alice in, wait for discovery, select main and wait for a stored snapshot.
fn alice_with_main(coordinator: &CalendarCoordinator, signal: &Signal) -> ProfileId {
    coordinator.login(creds(ALICE)).unwrap();
    let view = wait_for(coordinator, signal, "alice discovered", |view| {
        view.profiles
            .iter()
            .any(|p| p.key.login() == ALICE && p.profile.is_some() && p.collections.len() == 2)
    });
    let id = alice_id(&view);
    coordinator
        .set_selected(id, url(ALICE_MAIN), true)
        .unwrap();
    wait_for(coordinator, signal, "alice main ready", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN))
                .map_or(false, |c| c.status == CollectionStatus::Ready)
        })
    });
    id
}

// ---- tests: cadence, statuses, empty success, failure -------------------

#[test]
fn login_discovers_and_a_manual_refresh_produces_statuses_and_five_minute_cadence() {
    let dir = TestDir::new("cadence");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Hello"]);
    let id = alice_with_main(&coordinator, &signal);

    let view = coordinator.view();
    let profile = view.profile(id).unwrap();
    assert!(profile.authorized);
    assert!(!profile.paused);
    assert_eq!(profile.interval_minutes, 5);
    assert_eq!(profile.collections.len(), 2);
    assert_eq!(profile.selected_count(), 1);
    let main = collection(&view, id, ALICE_MAIN);
    assert_eq!(main.status, CollectionStatus::Ready);
    assert_eq!(main.last_success_at, Some(t0()));
    assert_eq!(main.last_success_age, Some(Duration::ZERO));
    assert_eq!(main.last_attempt_at, Some(t0()));
    assert!(main.error.is_none());
    assert_eq!(main.next_attempt_at, Some(t0() + Duration::from_secs(300)));
    let snapshot = main.snapshot.as_ref().expect("stored snapshot");
    assert_eq!(snapshot.fetched_at, t0());
    let titles: Vec<&str> = snapshot.events.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, vec!["Hello"]);
    // The other collection stays simply not selected.
    let work = collection(&view, id, ALICE_WORK);
    assert_eq!(work.status, CollectionStatus::NotSelected);
    assert!(work.snapshot.is_none());
    assert_eq!(profile.next_refresh_at, Some(t0() + Duration::from_secs(300)));

    // 299 seconds later nothing happens; at 300 seconds the next cycle starts.
    let reports_before = fake.report_count(ALICE_MAIN);
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(299));
    assert_eq!(fake.report_count(ALICE_MAIN), reports_before);
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    let view = wait_for(&coordinator, &signal, "second cycle", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                c.last_success_at == Some(t0() + Duration::from_secs(300))
            })
        })
    });
    assert_eq!(fake.report_count(ALICE_MAIN), reports_before + 1);
    let main = collection(&view, id, ALICE_MAIN);
    assert_eq!(main.last_success_at, Some(t0() + Duration::from_secs(300)));
    coordinator.shutdown();
}

#[test]
fn empty_success_clears_the_snapshot_and_a_temporary_failure_keeps_it() {
    let dir = TestDir::new("empty-failure");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Old"]);
    let id = alice_with_main(&coordinator, &signal);

    // A complete empty answer replaces the snapshot with an empty one.
    fake.set_events(ALICE_MAIN, &[]);
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "empty success", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN))
                .and_then(|c| c.snapshot.as_ref())
                .map_or(false, |s| s.events.is_empty())
        })
    });
    let main = collection(&view, id, ALICE_MAIN);
    assert_eq!(main.status, CollectionStatus::Ready);
    assert!(main.snapshot.is_some());
    assert_eq!(main.snapshot.as_ref().unwrap().events.len(), 0);

    // A temporary failure keeps the last complete snapshot (still empty).
    fake.set_events(ALICE_MAIN, &["ignored"]);
    fake.queue_report(ALICE_MAIN, Reply::Status(500));
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "temporary failure", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN))
                .map_or(false, |c| c.status == CollectionStatus::Failed)
        })
    });
    let main = collection(&view, id, ALICE_MAIN);
    assert_eq!(
        main.error,
        Some(CalendarError::UnexpectedStatus { status: 500 })
    );
    assert!(main.snapshot.is_some(), "the complete snapshot survives a temporary error");
    assert_eq!(main.snapshot.as_ref().unwrap().events.len(), 0);
    assert_eq!(main.next_attempt_at, Some(t0() + Duration::from_secs(300)));
    let profile = view.profile(id).unwrap();
    assert!(profile.authorized);
    assert_eq!(profile.next_refresh_at, Some(t0() + Duration::from_secs(300)));

    // A manual retry (the "повтор" command) clears the error and stores the new events.
    fake.set_events(ALICE_MAIN, &["Fresh"]);
    coordinator.retry_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "recovery", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                c.status == CollectionStatus::Ready && c.error.is_none()
            })
        })
    });
    let main = collection(&view, id, ALICE_MAIN);
    let titles: Vec<&str> = main
        .snapshot
        .as_ref()
        .unwrap()
        .events
        .iter()
        .map(|e| e.title.as_str())
        .collect();
    assert_eq!(titles, vec!["Fresh"]);
    coordinator.shutdown();
}


// ---- tests: retry rules ------------------------------------------------

#[test]
fn backoff_minutes_are_one_to_sixty_and_rate_limit_deadline_respects_retry_after() {
    assert_eq!(backoff_minutes(0), 0);
    let got: Vec<u64> = (1..=9).map(backoff_minutes).collect();
    assert_eq!(got, vec![1, 2, 4, 8, 16, 32, 60, 60, 60]);
    let base = now(10_000);
    assert_eq!(rate_limit_deadline(1, base, None), base + Duration::from_secs(60));
    assert_eq!(
        rate_limit_deadline(1, base, Some(RetryAfter::Seconds(120))),
        base + Duration::from_secs(120)
    );
    assert_eq!(
        rate_limit_deadline(1, base, Some(RetryAfter::Seconds(5))),
        base + Duration::from_secs(60)
    );
    assert_eq!(
        rate_limit_deadline(3, base, Some(RetryAfter::Seconds(600))),
        base + Duration::from_secs(600)
    );
    assert_eq!(
        rate_limit_deadline(
            3,
            base,
            Some(RetryAfter::DateTime(base + Duration::from_secs(30)))
        ),
        base + Duration::from_secs(240)
    );
}

#[test]
fn rate_limits_double_from_one_to_sixty_minutes_and_reset_after_a_full_success() {
    let dir = TestDir::new("backoff");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["limited"]);
    let id = alice_with_main(&coordinator, &signal);

    let expected = [1u64, 2, 4, 8, 16, 32, 60, 60];
    let mut at = t0();
    for (index, minutes) in expected.iter().enumerate() {
        let status = if index % 2 == 0 { 429 } else { 503 };
        fake.queue_report(ALICE_MAIN, Reply::Status(status));
        if index == 0 {
            coordinator.refresh_now(id).unwrap();
        } else {
            tick_at(&coordinator, &signal, &clock, at);
        }
        let deadline = at + Duration::from_secs(minutes * 60);
        let view = wait_for(&coordinator, &signal, "rate limit deadline", |view| {
            view.profile(id)
                .map_or(false, |profile| profile.retry_after_until == Some(deadline))
        });
        let profile = view.profile(id).unwrap();
        assert_eq!(profile.next_refresh_at, Some(deadline));
        let main = collection(&view, id, ALICE_MAIN);
        assert_eq!(main.status, CollectionStatus::Failed);
        assert_eq!(
            main.error,
            Some(CalendarError::RateLimited {
                status,
                retry_after: None
            })
        );
        assert!(main.snapshot.is_some(), "a limit keeps the complete snapshot");
        assert_eq!(main.next_attempt_at, Some(deadline));

        // A manual refresh inside the gate does not bypass it and sends nothing.
        let before = fake.total_requests();
        coordinator.refresh_now(id).unwrap();
        thread::sleep(Duration::from_millis(30));
        assert_eq!(fake.total_requests(), before, "manual refresh bypassed the gate");
        assert_eq!(coordinator.view().profile(id).unwrap().retry_after_until, Some(deadline));
        at = deadline;
    }

    // A full successful cycle resets the limit level to one minute.
    tick_at(&coordinator, &signal, &clock, at);
    let view = wait_for(&coordinator, &signal, "success after limit", |view| {
        view.profile(id).map_or(false, |profile| {
            profile.retry_after_until.is_none()
                && profile
                    .collection(&url(ALICE_MAIN))
                    .map_or(false, |main| main.status == CollectionStatus::Ready)
        })
    });
    assert_eq!(
        view.profile(id).unwrap().next_refresh_at,
        Some(at + Duration::from_secs(300))
    );
    fake.queue_report(ALICE_MAIN, Reply::Status(429));
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "reset backoff", |view| {
        view.profile(id)
            .map_or(false, |profile| profile.retry_after_until == Some(at + Duration::from_secs(60)))
    });
    assert_eq!(
        view.profile(id).unwrap().next_refresh_at,
        Some(at + Duration::from_secs(60))
    );
    coordinator.shutdown();
}

#[test]
fn retry_after_is_never_shortened_even_by_a_manual_refresh() {
    let dir = TestDir::new("retry-after");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["fixture"]);
    let id = alice_with_main(&coordinator, &signal);

    fake.queue_report(
        ALICE_MAIN,
        Reply::StatusRetry(429, RetryAfter::Seconds(120)),
    );
    coordinator.refresh_now(id).unwrap();
    let deadline = t0() + Duration::from_secs(120);
    wait_for(&coordinator, &signal, "retry-after deadline", |view| {
        view.profile(id)
            .map_or(false, |profile| profile.retry_after_until == Some(deadline))
    });

    // Halfway: neither the timer nor a manual refresh sends anything.
    let before = fake.total_requests();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(60));
    assert_eq!(fake.total_requests(), before);
    coordinator.refresh_now(id).unwrap();
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.total_requests(), before);

    // At the deadline the cycle runs and succeeds.
    tick_at(&coordinator, &signal, &clock, deadline);
    wait_for(&coordinator, &signal, "after retry-after", |view| {
        view.profile(id).map_or(false, |profile| {
            profile.retry_after_until.is_none()
                && profile
                    .collection(&url(ALICE_MAIN))
                    .map_or(false, |main| main.status == CollectionStatus::Ready)
        })
    });

    // A large Retry-After from a 503 wins over the one-minute base.
    fake.queue_report(
        ALICE_MAIN,
        Reply::StatusRetry(503, RetryAfter::Seconds(3600)),
    );
    coordinator.refresh_now(id).unwrap();
    let far = deadline + Duration::from_secs(3600);
    wait_for(&coordinator, &signal, "large retry-after", |view| {
        view.profile(id)
            .map_or(false, |profile| profile.retry_after_until == Some(far))
    });

    // After a full success a short Retry-After never shortens the base minute.
    tick_at(&coordinator, &signal, &clock, far);
    wait_for(&coordinator, &signal, "after large retry-after", |view| {
        view.profile(id).map_or(false, |profile| {
            profile.retry_after_until.is_none()
                && profile
                    .collection(&url(ALICE_MAIN))
                    .map_or(false, |main| main.status == CollectionStatus::Ready)
        })
    });
    fake.queue_report(
        ALICE_MAIN,
        Reply::StatusRetry(429, RetryAfter::Seconds(5)),
    );
    coordinator.refresh_now(id).unwrap();
    wait_for(&coordinator, &signal, "short retry-after", |view| {
        view.profile(id)
            .map_or(false, |profile| profile.retry_after_until == Some(far + Duration::from_secs(60)))
    });
    coordinator.shutdown();
}

// ---- tests: pause and manual requests ----------------------------------

#[test]
fn pause_stops_automatic_requests_but_a_manual_refresh_still_runs() {
    let dir = TestDir::new("pause");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["before pause"]);
    let id = alice_with_main(&coordinator, &signal);

    coordinator.set_paused(id, true).unwrap();
    let view = wait_for(&coordinator, &signal, "paused", |view| {
        view.profile(id)
            .map_or(false, |profile| profile.paused && profile.next_refresh_at.is_none())
    });
    assert_eq!(
        collection(&view, id, ALICE_MAIN).status,
        CollectionStatus::Paused
    );
    let before = fake.total_requests();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    assert_eq!(fake.total_requests(), before, "pause still sent a request");

    // A manual refresh is allowed while paused and stores the answer.
    fake.set_events(ALICE_MAIN, &["manual while paused"]);
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "manual while paused", |view| {
        view.profile(id).map_or(false, |profile| {
            profile
                .collection(&url(ALICE_MAIN))
                .and_then(|collection| collection.snapshot.as_ref())
                .map_or(false, |snapshot| {
                    snapshot.events.iter().any(|e| e.title == "manual while paused")
                })
        })
    });
    assert!(view.profile(id).unwrap().paused);
    assert!(view.profile(id).unwrap().next_refresh_at.is_none());
    let after_manual = fake.total_requests();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(900));
    assert_eq!(fake.total_requests(), after_manual);

    // Unpause resumes automatic cycles. Wait for that full automatic cycle
    // with its REPORT proof: a snapshot fetched at the new clock value.
    let auto_time = t0() + Duration::from_secs(900);
    let auto_reports = fake.report_count(ALICE_MAIN);
    coordinator.set_paused(id, false).unwrap();
    wait_for(&coordinator, &signal, "unpaused", |view| {
        view.profile(id).map_or(false, |profile| !profile.paused)
    });
    fake.wait_report_count(ALICE_MAIN, auto_reports + 1);
    wait_for(&coordinator, &signal, "automatic cycle after unpause", |view| {
        view.profile(id).map_or(false, |profile| {
            !profile.in_flight
                && profile.next_refresh_at == Some(auto_time + Duration::from_secs(300))
                && profile
                    .collection(&url(ALICE_MAIN))
                    .map_or(false, |main| main.last_success_at == Some(auto_time))
        })
    });
    assert_eq!(fake.report_count(ALICE_MAIN), auto_reports + 1);

    // Pausing while a specific, already entered held REPORT is in flight
    // still records its result, but schedules no further automatic cycle.
    let held_reports = fake.report_count(ALICE_MAIN);
    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Events(vec!["held".into()]))),
    );
    coordinator.refresh_now(id).unwrap();
    // The transport records a request only when its worker has entered the
    // hold; this is the REPORT of this cycle, not discovery before it.
    fake.wait_report_count(ALICE_MAIN, held_reports + 1);
    wait_for(&coordinator, &signal, "held report in flight", |view| {
        view.profile(id).map_or(false, |profile| {
            profile.in_flight
                && collection(view, id, ALICE_MAIN).status == CollectionStatus::InFlight
        })
    });
    coordinator.set_paused(id, true).unwrap();
    wait_for(&coordinator, &signal, "paused in flight", |view| {
        view.profile(id).map_or(false, |profile| {
            profile.paused && profile.in_flight && profile.next_refresh_at.is_none()
        })
    });
    let at_pause = fake.total_requests();
    gate.release();
    let view = wait_for(&coordinator, &signal, "result after pause", |view| {
        view.profile(id).map_or(false, |profile| {
            !profile.in_flight
                && profile
                    .collection(&url(ALICE_MAIN))
                    .map_or(false, |main| {
                        main.snapshot.as_ref().map_or(false, |snapshot| {
                            snapshot.events.iter().any(|e| e.title == "held")
                        })
                    })
        })
    });
    assert!(view.profile(id).unwrap().next_refresh_at.is_none());
    // After the paused cycle finished nothing else is sent.
    assert_eq!(fake.total_requests(), at_pause);
    let after_result = fake.total_requests();
    tick_at(&coordinator, &signal, &clock, auto_time + Duration::from_secs(600));
    assert_eq!(fake.total_requests(), after_result);
    coordinator.shutdown();
}

#[test]
fn repeated_manual_requests_coalesce_and_only_one_operation_per_profile_is_in_flight() {
    let dir = TestDir::new("coalesce");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["first"]);
    let id = alice_with_main(&coordinator, &signal);
    let start = fake.report_count(ALICE_MAIN);

    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Events(vec!["Held".into()]))),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, start + 1);
    wait_for(&coordinator, &signal, "in flight", |view| {
        view.profile(id).map_or(false, |profile| {
            profile.in_flight
                && collection(view, id, ALICE_MAIN).status == CollectionStatus::InFlight
        })
    });
    let during = fake.total_requests();

    // Three more manual requests while the one operation is running: no new
    // network request and no second begin for the profile.
    for _ in 0..3 {
        coordinator.refresh_now(id).unwrap();
    }
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.total_requests(), during);

    gate.release();
    fake.wait_report_count(ALICE_MAIN, start + 2);
    wait_for(&coordinator, &signal, "coalesced cycle finished", |view| {
        view.profile(id).map_or(false, |profile| {
            !profile.in_flight && profile.next_refresh_at == Some(t0() + Duration::from_secs(300))
        })
    });
    // The three manual requests became exactly one extra cycle.
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.report_count(ALICE_MAIN), start + 2);
    coordinator.shutdown();
}

#[test]
fn accounts_are_independent_and_a_rate_limit_of_one_does_not_touch_the_other() {
    let dir = TestDir::new("independent");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["alice event"]);
    fake.set_events(BOB_MAIN, &["bob event"]);

    coordinator.login(creds(ALICE)).unwrap();
    wait_for(&coordinator, &signal, "alice discovered", |view| {
        view.profiles
            .iter()
            .any(|p| p.key.login() == ALICE && p.collections.len() == 2)
    });
    coordinator.login(creds(BOB)).unwrap();
    let view = wait_for(&coordinator, &signal, "bob discovered", |view| {
        view.profiles
            .iter()
            .any(|p| p.key.login() == BOB && p.collections.len() == 1)
    });
    let alice = alice_id(&view);
    let bob = bob_id(&view);
    coordinator.set_selected(alice, url(ALICE_MAIN), true).unwrap();
    coordinator.set_selected(bob, url(BOB_MAIN), true).unwrap();
    wait_for(&coordinator, &signal, "both ready", |view| {
        view.profile(alice).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN))
                .map_or(false, |c| c.status == CollectionStatus::Ready)
        }) && view.profile(bob).map_or(false, |p| {
            p.collection(&url(BOB_MAIN))
                .map_or(false, |c| c.status == CollectionStatus::Ready)
        })
    });

    // Alice is held in flight; Bob still completes his own cycle.
    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Events(vec!["alice held".into()]))),
    );
    coordinator.refresh_now(alice).unwrap();
    fake.wait_report_count(ALICE_MAIN, 2);
    let bob_before = fake.report_count(BOB_MAIN);
    coordinator.refresh_now(bob).unwrap();
    fake.wait_report_count(BOB_MAIN, bob_before + 1);
    wait_for(&coordinator, &signal, "bob ready while alice held", |view| {
        view.profile(bob).map_or(false, |p| {
            p.collection(&url(BOB_MAIN))
                .map_or(false, |c| c.status == CollectionStatus::Ready && !p.in_flight)
        }) && view.profile(alice).map_or(false, |p| p.in_flight)
    });
    gate.release();
    wait_for(&coordinator, &signal, "alice released", |view| {
        view.profile(alice).map_or(false, |p| !p.in_flight)
    });

    // A rate limit of Alice does not gate Bob.
    fake.queue_report(ALICE_MAIN, Reply::Status(429));
    coordinator.refresh_now(alice).unwrap();
    wait_for(&coordinator, &signal, "alice limited", |view| {
        view.profile(alice)
            .map_or(false, |p| p.retry_after_until == Some(t0() + Duration::from_secs(60)))
    });
    let bob_after = fake.report_count(BOB_MAIN);
    coordinator.refresh_now(bob).unwrap();
    fake.wait_report_count(BOB_MAIN, bob_after + 1);
    let view = wait_for(&coordinator, &signal, "bob after alice limit", |view| {
        view.profile(bob).map_or(false, |p| {
            !p.in_flight && p.retry_after_until.is_none()
        })
    });
    assert!(view.profile(bob).unwrap().authorized);
    coordinator.shutdown();
}


// ---- tests: invalidation -----------------------------------------------

#[test]
fn a_changed_week_or_zone_version_invalidates_an_inflight_answer() {
    let dir = TestDir::new("zone-invalidate");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);

    // --- a new week: the old answer for the old week must not be applied.
    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(
            gate.clone(),
            Box::new(Reply::Events(vec!["late old week".into()])),
        ),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, 2);
    wait_for(&coordinator, &signal, "in flight before week change", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });

    let zone2 = moscow_zone(monday_2027_01_04(), false);
    coordinator.set_zone(Some(zone2.clone())).unwrap();
    let view = wait_for(&coordinator, &signal, "new week zone", |view| {
        view.zone.as_ref().map(|z| z.version()) == Some(zone2.version())
    });
    assert!(collection(&view, id, ALICE_MAIN).snapshot.is_none());
    assert_ne!(
        collection(&view, id, ALICE_MAIN).status,
        CollectionStatus::Ready
    );

    fake.set_event_day("20270104");
    clock.set(t0() + Duration::from_secs(500));
    gate.release();
    fake.wait_report_count(ALICE_MAIN, 3);
    let view = wait_for(&coordinator, &signal, "new week answer", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                c.status == CollectionStatus::Ready
                    && c.last_success_at == Some(t0() + Duration::from_secs(500))
            })
        })
    });
    let titles: Vec<String> = collection(&view, id, ALICE_MAIN)
        .snapshot
        .as_ref()
        .unwrap()
        .events
        .iter()
        .map(|e| e.title.clone())
        .collect();
    assert_eq!(titles, vec!["Initial".to_owned()]);

    // --- the same week, a new verified zone version (equal offset): the
    // old ticket must be stale even though set_week would see an equal week.
    let zone3 = moscow_zone(monday_2027_01_04(), true);
    assert_eq!(zone3.calendar_week(), zone2.calendar_week());
    assert_ne!(zone3.version(), zone2.version());
    let gate2 = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(
            gate2.clone(),
            Box::new(Reply::Events(vec!["late old version".into()])),
        ),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, 4);
    wait_for(&coordinator, &signal, "in flight before zone version", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });
    coordinator.set_zone(Some(zone3.clone())).unwrap();
    wait_for(&coordinator, &signal, "new zone version", |view| {
        view.zone.as_ref().map(|z| z.version()) == Some(zone3.version())
    });
    clock.set(t0() + Duration::from_secs(1000));
    gate2.release();
    fake.wait_report_count(ALICE_MAIN, 5);
    let view = wait_for(&coordinator, &signal, "answer after version change", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                c.status == CollectionStatus::Ready
                    && c.last_success_at == Some(t0() + Duration::from_secs(1000))
            })
        })
    });
    let titles: Vec<String> = collection(&view, id, ALICE_MAIN)
        .snapshot
        .as_ref()
        .unwrap()
        .events
        .iter()
        .map(|e| e.title.clone())
        .collect();
    assert_eq!(titles, vec!["Initial".to_owned()]);
    coordinator.shutdown();
    coordinator.join_owner();
}

// ---- T-011: real CalendarWindow -> two account views -> frame/tooltip ->
// revocation/disconnect with a held reply -> protected-vault restart -> demo.
// Only local fixtures and a temporary DPAPI vault are used here.

use w_clock::storage::{Storage, STATE_FILE_NAME};

/// Counts Transport::send returns and wakes a Condvar, so a test can wait for
/// the scripted reply to be delivered without sleeping for a guessed interval.
struct ObservedTransport {
    inner: Arc<FakeDav>,
    completed: Mutex<usize>,
    completed_cv: Condvar,
}

impl ObservedTransport {
    fn new(inner: Arc<FakeDav>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            completed: Mutex::new(0),
            completed_cv: Condvar::new(),
        })
    }

    fn completed(&self) -> usize {
        *self.completed.lock().unwrap()
    }

    fn wait_completed(&self, target: usize) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut done = self.completed.lock().unwrap();
        while *done < target {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timeout waiting for a fixture response to finish");
            let (next, _) = self.completed_cv.wait_timeout(done, left).unwrap();
            done = next;
        }
    }
}

impl Transport for ObservedTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let result = Transport::send(&*self.inner, request);
        *self.completed.lock().unwrap() += 1;
        self.completed_cv.notify_all();
        result
    }
}

fn windows_e2e_source() -> crate::tests::UtcSource {
    crate::tests::UtcSource {
        local: crate::tests::local(2026, 12, 28, 10, 0, 45, 0),
        utc: crate::tests::schedule_utc_minute(2026, 12, 28, 7, 0),
    }
}

fn windows_e2e_state(list: &ScheduleList) -> crate::ShellState {
    crate::tests::ring_state(list.clone(), windows_e2e_source())
}

fn windows_e2e_wait_ready(window: &crate::calendar_sync::window::CalendarWindow) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !window.is_ready() {
        if let Some(error) = window.startup_error() {
            panic!("calendar window startup failed: {error}");
        }
        assert!(Instant::now() < deadline, "timeout waiting for the calendar window startup");
        thread::sleep(Duration::from_millis(2));
    }
}

fn windows_e2e_wait_view(
    window: &crate::calendar_sync::window::CalendarWindow,
    label: &str,
    predicate: impl Fn(&CalendarView) -> bool,
) -> Arc<CalendarView> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(view) = window.view() {
            if predicate(&view) {
                return view;
            }
        } else if let Some(error) = window.startup_error() {
            panic!("calendar window startup failed while waiting for {label}: {error}");
        }
        assert!(Instant::now() < deadline, "timeout waiting for {label}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn windows_e2e_frame(
    state: &mut crate::ShellState,
    view: &CalendarView,
    probe: &MoscowProbe,
) {
    let prepared = crate::prepare_view_with(
        &state.renderer,
        640.0,
        state.source.as_ref(),
        false,
        &state.saved,
        state.show_week_arc,
        &state.calendar_zone,
        probe,
        Some(view),
    )
    .expect("the local fixture frame must render");
    assert!(prepared.calendar.is_some(), "a verified local week must project");
    state.adopt_view(prepared);
    assert_eq!(
        state.calendar_applied_version(),
        view.version,
        "the adopted frame carries its own coordinator view version"
    );
}

/// Checks the displayed frame, the one shared layout and both tooltips, then
/// returns the projected calendar titles sorted for assertions.
fn windows_e2e_tooltip_titles(state: &crate::ShellState, local_layers: usize) -> Vec<String> {
    let frame = state.frame.as_ref().expect("one adopted (shown) frame");
    let projection = frame.calendar.as_ref().expect("calendar projection in the frame");
    assert_eq!(projection.local_layer_count, local_layers);
    assert_eq!(projection.view_version, frame.calendar_view_version);
    for local in 0..local_layers {
        assert!(
            frame.layout.band_for_layer(local).is_some(),
            "local schedule layer {local} is in the shared layout"
        );
    }
    let mut titles = Vec::new();
    assert_eq!(
        projection
            .layers
            .iter()
            .map(|layer| layer.layer_index)
            .collect::<Vec<_>>(),
        (local_layers..local_layers + projection.layers.len()).collect::<Vec<_>>(),
        "calendar layers follow every local layer in the one shared stack"
    );
    for layer in &projection.layers {
        assert!(layer.layer_index >= local_layers);
        let band = frame
            .layout
            .band_for_layer(layer.layer_index)
            .expect("every projected calendar layer has a measured Paper band");
        let layer_titles: Vec<String> = projection.instances[layer.instances.clone()]
            .iter()
            .map(|instance| instance.event.title.clone())
            .collect();
        assert_eq!(layer_titles.len(), 1, "this fixture has one event per account");
        // The fake server's 09:00-10:00Z event is 12:00-13:00 in the
        // verified Moscow week. Hit its midpoint through the displayed layout.
        let angle = ((12 * 3600 + 30 * 60) as f32) * 360.0 / 604_800.0;
        let point = crate::paper::Point::from_polar(
            frame.layout.center,
            band.centerline_radius,
            angle,
        );
        let target = crate::calendar_sync::tooltip::target_at_physical(
            &frame.layout,
            frame.presentation.width,
            projection,
            point.x,
            point.y,
        )
        .expect("the displayed band is hit at the event's local dial angle");
        assert_eq!(target.layer_index, layer.layer_index);
        let now = crate::calendar_sync::tooltip::TooltipNow {
            utc_second: frame.utc_second,
            local_second: frame.local_second,
        };
        let tooltip = crate::calendar_sync::tooltip::build_tooltip(
            projection,
            target.layer_index,
            target.dial_second,
            now,
        )
        .expect("a tooltip from the same shown frame and instance index");
        assert_eq!(tooltip.matches.len(), 1);
        assert_eq!(tooltip.matches[0].title, layer_titles[0]);
        let countdown = tooltip.matches[0]
            .countdown
            .expect("the fixture event has not started at the frame time");
        assert_eq!(
            countdown.kind,
            crate::calendar_sync::tooltip::TooltipCountdownKind::UntilStart
        );
        // 07:00:45Z -> 09:00:00Z is 119 min 15 s, shown as a ceiling of 120.
        assert_eq!(countdown.minutes, 120);
        titles.extend(layer_titles);
    }
    titles.sort();
    titles
}

fn windows_e2e_contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn windows_end_to_end_two_accounts_frame_tooltip_revocation_disconnect_restart_and_demo() {
    let dir = TestDir::new("windows-e2e");
    let vault_path = dir.vault_path();
    let fake = FakeDav::new();
    fake.set_events(ALICE_MAIN, &["Alice planning"]);
    fake.set_events(BOB_MAIN, &["Bob review"]);
    let clock = ManualClock::new(t0());
    let observed = ObservedTransport::new(fake.clone());
    let zone = current_zone();
    let zone_version = zone.version();
    let probe = MoscowProbe { dst_disabled: false };

    // The local schedules live in a separate temp directory from the calendar
    // vault and are already saved before the calendar flow starts.
    let schedules_dir = dir.path.join("schedules");
    let storage = Storage::in_dir(&schedules_dir);
    let local_list = crate::tests::deepseek_list(2);
    storage.save(&local_list).unwrap();
    let schedule_path = schedules_dir.join(STATE_FILE_NAME);
    let schedule_bytes = fs::read(&schedule_path).unwrap();

    let window = crate::calendar_sync::window::CalendarWindow::spawn_with_transport(
        vault_path.clone(),
        observed.clone(),
        clock.clone(),
    );
    windows_e2e_wait_ready(&window);
    let coordinator = window.coordinator().expect("the window coordinator handle");
    coordinator.set_zone(Some(zone.clone())).unwrap();
    coordinator.login(creds(ALICE)).unwrap();
    let view = windows_e2e_wait_view(&window, "alice discovery and verified zone", |view| {
        view.zone.as_ref().map(|zone| zone.version()) == Some(zone_version)
            && view.profiles.iter().any(|profile| {
                profile.key.login() == ALICE
                    && profile.principal.is_some()
                    && profile.collections.len() == 2
            })
    });
    let alice = alice_id(&view);
    coordinator.set_selected(alice, url(ALICE_MAIN), true).unwrap();
    windows_e2e_wait_view(&window, "alice main snapshot", |view| {
        view.profile(alice).is_some_and(|profile| {
            profile.collection(&url(ALICE_MAIN)).is_some_and(|collection| {
                collection.status == CollectionStatus::Ready
                    && collection.snapshot.as_ref().is_some_and(|snapshot| {
                        snapshot.events.iter().any(|event| event.title == "Alice planning")
                    })
            })
        })
    });
    coordinator.login(creds(BOB)).unwrap();
    let view = windows_e2e_wait_view(&window, "bob discovery", |view| {
        view.profiles.iter().any(|profile| {
            profile.key.login() == BOB && profile.collections.len() == 1
        })
    });
    let bob = bob_id(&view);
    coordinator.set_selected(bob, url(BOB_MAIN), true).unwrap();
    let view = windows_e2e_wait_view(&window, "both accounts ready", |view| {
        [("Alice planning", alice), ("Bob review", bob)]
            .into_iter()
            .all(|(title, id)| {
                view.profile(id).is_some_and(|profile| {
                    profile.authorized
                        && profile.collection(&url(if id == alice { ALICE_MAIN } else { BOB_MAIN }))
                            .is_some_and(|collection| {
                                collection.status == CollectionStatus::Ready
                                    && collection.snapshot.as_ref().is_some_and(|snapshot| {
                                        snapshot.events.iter().any(|event| event.title == title)
                                    })
                            })
                })
            })
    });

    // The durable file is encrypted, and the local schedule bytes were not
    // touched by opening, logging in or projecting the calendar.
    let vault_bytes = fs::read(&vault_path).expect("the temp vault was written");
    for secret in [ALICE, BOB, PASSWORD, "Alice planning", "Bob review"] {
        assert!(
            !windows_e2e_contains(&vault_bytes, secret),
            "the protected vault file must not contain plaintext fixture data"
        );
    }
    assert_eq!(fs::read(&schedule_path).unwrap(), schedule_bytes);

    let mut state = windows_e2e_state(&local_list);
    windows_e2e_frame(&mut state, &view, &probe);
    assert_eq!(
        windows_e2e_tooltip_titles(&state, 2),
        vec!["Alice planning".to_owned(), "Bob review".to_owned()]
    );
    assert_eq!(state.saved, local_list, "projecting calendars never edits the local schedules");

    // 401 arrives only after the gate opens while the account is in flight.
    // Until then the previously successful account stays in the shown frame.
    let before = fake.report_count(ALICE_MAIN);
    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Status(401))),
    );
    coordinator.refresh_now(alice).unwrap();
    fake.wait_report_count(ALICE_MAIN, before + 1);
    let in_flight = windows_e2e_wait_view(&window, "alice refresh in flight", |view| {
        view.profile(alice).is_some_and(|profile| profile.in_flight)
    });
    windows_e2e_frame(&mut state, &in_flight, &probe);
    assert_eq!(
        windows_e2e_tooltip_titles(&state, 2),
        vec!["Alice planning".to_owned(), "Bob review".to_owned()],
        "a pending reply cannot change the frame before it is accepted"
    );
    gate.release();
    let after_401 = windows_e2e_wait_view(&window, "late 401 hides alice", |view| {
        view.profile(alice)
            .is_some_and(|profile| !profile.authorized && !profile.in_flight)
    });
    assert!(after_401
        .profile(alice)
        .unwrap()
        .collection(&url(ALICE_MAIN))
        .unwrap()
        .snapshot
        .is_none());
    assert!(after_401.profile(bob).is_some_and(|profile| {
        profile.authorized
            && profile
                .collection(&url(BOB_MAIN))
                .is_some_and(|collection| collection.status == CollectionStatus::Ready)
    }));
    windows_e2e_frame(&mut state, &after_401, &probe);
    assert_eq!(
        windows_e2e_tooltip_titles(&state, 2),
        vec!["Bob review".to_owned()],
        "401 hides only Alice's calendar layer and tooltip; Bob and local rings stay"
    );

    // A new login restores Alice and her selected collection in the same vault.
    fake.set_events(ALICE_MAIN, &["Alice recovered"]);
    coordinator.login(creds(ALICE)).unwrap();
    let recovered = windows_e2e_wait_view(&window, "alice recovered after login", |view| {
        view.profile(alice).is_some_and(|profile| {
            profile.authorized
                && profile.collection(&url(ALICE_MAIN)).is_some_and(|collection| {
                    collection.status == CollectionStatus::Ready
                        && collection.snapshot.as_ref().is_some_and(|snapshot| {
                            snapshot.events.iter().any(|event| event.title == "Alice recovered")
                        })
                })
        })
    });
    windows_e2e_frame(&mut state, &recovered, &probe);
    assert_eq!(
        windows_e2e_tooltip_titles(&state, 2),
        vec!["Alice recovered".to_owned(), "Bob review".to_owned()]
    );

    // Disconnect Alice while her next REPORT is held; its late success must not
    // restore a layer, a profile or a tooltip.
    fake.set_events(ALICE_MAIN, &["Alice late after disconnect"]);
    let before = fake.report_count(ALICE_MAIN);
    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(
            gate.clone(),
            Box::new(Reply::Events(vec!["Alice late after disconnect".to_owned()])),
        ),
    );
    coordinator.refresh_now(alice).unwrap();
    fake.wait_report_count(ALICE_MAIN, before + 1);
    windows_e2e_wait_view(&window, "alice refresh before disconnect", |view| {
        view.profile(alice).is_some_and(|profile| profile.in_flight)
    });
    coordinator.disconnect(alice_key()).unwrap();
    let gone = windows_e2e_wait_view(&window, "alice removed after disconnect", |view| {
        view.profiles.iter().all(|profile| profile.key.login() != ALICE)
    });
    assert_eq!(gone.profiles.len(), 1);
    assert_eq!(gone.profiles[0].key.login(), BOB);
    windows_e2e_frame(&mut state, &gone, &probe);
    assert_eq!(
        windows_e2e_tooltip_titles(&state, 2),
        vec!["Bob review".to_owned()]
    );
    let requests_after_disconnect = fake.total_requests();
    let completed_before_release = observed.completed();
    gate.release();
    observed.wait_completed(completed_before_release + 1);
    // The only event that can publish after the disconnect is the worker's
    // stale result. Wait for that publication rather than for a timeout.
    let after_late = windows_e2e_wait_view(&window, "late disconnect reply handled", |view| {
        view.version > gone.version
    });
    assert!(after_late.profiles.iter().all(|profile| profile.key.login() != ALICE));
    assert_eq!(
        fake.total_requests(),
        requests_after_disconnect,
        "a stale reply must not start another request"
    );
    windows_e2e_frame(&mut state, &after_late, &probe);
    assert_eq!(
        windows_e2e_tooltip_titles(&state, 2),
        vec!["Bob review".to_owned()],
        "the late success after disconnect is not shown"
    );

    // Persisted pause and non-default interval must survive reopening the
    // DPAPI vault for the current user. Bob is paused so restart uses no net.
    coordinator.set_paused(bob, true).unwrap();
    coordinator.set_interval_minutes(bob, 17).unwrap();
    let before_close = windows_e2e_wait_view(&window, "bob paused with interval 17", |view| {
        view.profile(bob)
            .is_some_and(|profile| profile.paused && profile.interval_minutes == 17)
    });
    assert!(before_close
        .profile(bob)
        .and_then(|profile| profile.collection(&url(BOB_MAIN)))
        .and_then(|collection| collection.snapshot.as_ref())
        .is_some_and(|snapshot| snapshot.events.iter().any(|event| event.title == "Bob review")));
    let requests_before_close = fake.total_requests();
    window.close();
    coordinator.join_owner();
    drop(coordinator);
    drop(window);
    assert_eq!(fake.total_requests(), requests_before_close);

    {
        let reopened =
            CalendarVault::open(&vault_path, fake.clone()).expect("the temp vault reopens");
        let keys = reopened.profile_keys();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].login(), BOB);
        let settings = reopened
            .settings(&ProfileKey::yandex(BOB))
            .expect("bob's persisted settings");
        assert!(settings.paused);
        assert_eq!(settings.interval_minutes, 17);
        assert!(!settings.unfinished);
        assert!(!settings.deleting);
    }

    let requests_before_restart = fake.total_requests();
    let observed_restart = ObservedTransport::new(fake.clone());
    let window = crate::calendar_sync::window::CalendarWindow::spawn_with_transport(
        vault_path.clone(),
        observed_restart.clone(),
        clock.clone(),
    );
    windows_e2e_wait_ready(&window);
    let restored_initial = window.view().expect("restored coordinator view");
    assert_eq!(restored_initial.profiles.len(), 1);
    assert_eq!(restored_initial.profiles[0].key.login(), BOB);
    assert!(restored_initial.profiles[0].paused);
    assert_eq!(restored_initial.profiles[0].interval_minutes, 17);
    let coordinator = window.coordinator().unwrap();
    coordinator.set_zone(Some(zone.clone())).unwrap();
    let restored = windows_e2e_wait_view(&window, "paused bob snapshot restored", |view| {
        view.zone.as_ref().map(|zone| zone.version()) == Some(zone_version)
            && view.profile_by_key(&ProfileKey::yandex(BOB)).is_some_and(|profile| {
                profile.paused
                    && profile.interval_minutes == 17
                    && profile
                        .collection(&url(BOB_MAIN))
                        .and_then(|collection| collection.snapshot.as_ref())
                        .is_some_and(|snapshot| {
                            snapshot.events.iter().any(|event| event.title == "Bob review")
                        })
            })
    });
    assert_eq!(restored.profiles.len(), 1);
    assert_eq!(
        observed_restart.completed(),
        0,
        "the paused restored account issued no network request"
    );
    assert_eq!(fake.total_requests(), requests_before_restart);

    let loaded = storage.load().expect("the separate local schedules still load");
    assert_eq!(loaded.list, local_list);
    assert_eq!(fs::read(&schedule_path).unwrap(), schedule_bytes);
    let mut restored_state = windows_e2e_state(&loaded.list);
    windows_e2e_frame(&mut restored_state, &restored, &probe);
    assert_eq!(
        windows_e2e_tooltip_titles(&restored_state, 2),
        vec!["Bob review".to_owned()],
        "after restart only Bob's snapshot is restored; Alice is still gone"
    );
    let restored_vault_bytes = fs::read(&vault_path).unwrap();
    assert!(!windows_e2e_contains(&restored_vault_bytes, "Bob review"));
    assert!(!windows_e2e_contains(&restored_vault_bytes, BOB));
    window.close();
    coordinator.join_owner();
    drop(coordinator);
    drop(window);

    // Demo never resolves the calendar vault or starts its worker and never
    // renders the saved local schedules. The populated vault stays byte-equal.
    let vault_before_demo = fs::read(&vault_path).unwrap();
    let startups_before = crate::calendar_sync::window::startups();
    assert!(crate::start_calendar_bridge(true).is_none());
    assert_eq!(crate::calendar_sync::window::startups(), startups_before);
    assert_eq!(fs::read(&vault_path).unwrap(), vault_before_demo);
    let mut demo_state = crate::tests::ring_state(local_list.clone(), windows_e2e_source());
    demo_state.demo_enabled = true;
    let demo = demo_state.prepare_view().expect("the demo frame renders");
    assert!(demo.calendar.is_none());
    assert!(demo.layout.rings.is_empty());
    assert_eq!(
        (demo.presentation.width, demo.presentation.height),
        (640, 640)
    );
    assert_eq!(fs::read(&vault_path).unwrap(), vault_before_demo);
    assert_eq!(fs::read(&schedule_path).unwrap(), schedule_bytes);
    assert_eq!(
        storage.load().unwrap().list,
        local_list,
        "demo and the calendar flow leave the user's local schedules intact"
    );
}


#[test]
fn selection_change_invalidates_an_inflight_answer_and_clears_the_snapshot() {
    let dir = TestDir::new("selection-invalidate");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);
    let before = fake.report_count(ALICE_MAIN);

    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(
            gate.clone(),
            Box::new(Reply::Events(vec!["late selected".into()])),
        ),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, before + 1);
    wait_for(&coordinator, &signal, "in flight before deselect", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });
    coordinator.set_selected(id, url(ALICE_MAIN), false).unwrap();
    let view = wait_for(&coordinator, &signal, "deselected", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN))
                .map_or(false, |c| !c.selected && c.snapshot.is_none())
        })
    });
    assert_eq!(
        collection(&view, id, ALICE_MAIN).status,
        CollectionStatus::NotSelected
    );
    gate.release();
    // The stale answer is dropped, a new cycle (discovery only, nothing is
    // selected) completes and no late snapshot appears.
    let view = wait_for(&coordinator, &signal, "after stale selection answer", |view| {
        view.profile(id).map_or(false, |p| {
            !p.in_flight && p.next_refresh_at == Some(t0() + Duration::from_secs(300))
        })
    });
    let main = collection(&view, id, ALICE_MAIN);
    assert!(main.snapshot.is_none());
    assert_eq!(main.status, CollectionStatus::NotSelected);
    assert_eq!(fake.report_count(ALICE_MAIN), before + 1);
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn disconnect_invalidates_an_inflight_answer_and_removes_the_account_at_once() {
    let dir = TestDir::new("disconnect");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);
    let before = fake.report_count(ALICE_MAIN);

    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(
            gate.clone(),
            Box::new(Reply::Events(vec!["late after disconnect".into()])),
        ),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, before + 1);
    wait_for(&coordinator, &signal, "in flight before disconnect", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });

    coordinator.disconnect(alice_key()).unwrap();
    let view = wait_for(&coordinator, &signal, "disconnected", |view| {
        view.profiles.iter().all(|p| p.key.login() != ALICE)
    });
    assert!(view.profile(id).is_none());
    let after_disconnect = fake.total_requests();
    gate.release();
    thread::sleep(Duration::from_millis(50));
    assert_eq!(fake.total_requests(), after_disconnect);
    let view = coordinator.view();
    assert!(view.profiles.iter().all(|p| p.key.login() != ALICE));
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(500));
    assert_eq!(fake.total_requests(), after_disconnect);
    coordinator.shutdown();
    coordinator.join_owner();

    // The disconnect is durable: a reopened vault has no trace of Alice.
    let reopened = CalendarVault::open(&dir.vault_path(), fake.clone()).unwrap();
    assert!(reopened.profile_keys().is_empty());
    assert!(reopened.pending_deletions().is_empty());
}


#[test]
fn old_profile_id_commands_do_not_address_the_reconnected_same_login() {
    let dir = TestDir::new("reconnect-new-profile-id");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let old_id = alice_with_main(&coordinator, &signal);

    // Disconnect removes the live profile. The same normalized login logging
    // in again gets a fresh ProfileId; the stable ProfileKey is unchanged.
    coordinator.disconnect(alice_key()).unwrap();
    wait_for(&coordinator, &signal, "disconnected", |view| {
        view.profiles.iter().all(|p| p.key.login() != ALICE)
    });
    fake.set_events(ALICE_MAIN, &["after reconnect"]);
    coordinator.login(creds(ALICE)).unwrap();
    let view = wait_for(&coordinator, &signal, "reconnected", |view| {
        view.profiles.iter().any(|p| {
            p.key.login() == ALICE && p.profile.is_some() && p.collections.len() == 2
        })
    });
    let new_id = alice_id(&view);
    assert_ne!(new_id, old_id, "a reconnect must not reuse the old ProfileId");
    // The disconnected account lost its local selection; select main again
    // through the new live handle.
    coordinator.set_selected(new_id, url(ALICE_MAIN), true).unwrap();
    wait_for(&coordinator, &signal, "reconnected main ready", |view| {
        view.profile(new_id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN))
                .map_or(false, |c| c.status == CollectionStatus::Ready)
        })
    });

    // Commands saved against the old live handle must not reach the new
    // session, although the stable login key is the same.
    let before = fake.total_requests();
    let version = coordinator.view().version;
    coordinator.set_paused(old_id, true).unwrap();
    coordinator.set_interval_minutes(old_id, 60).unwrap();
    coordinator.set_selected(old_id, url(ALICE_MAIN), false).unwrap();
    coordinator.refresh_now(old_id).unwrap();
    coordinator.tick().unwrap();
    let view = wait_for(&coordinator, &signal, "old commands processed", |view| {
        view.version > version
    });
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.total_requests(), before, "an old command started a request");
    let profile = view.profile(new_id).expect("new live profile");
    assert!(!profile.paused, "an old pause command reached the new session");
    assert_eq!(profile.interval_minutes, 5);
    let main = profile.collection(&url(ALICE_MAIN)).expect("reconnected main");
    assert!(main.selected, "an old selection command reached the new session");
    assert!(main.snapshot.as_ref().map_or(false, |snapshot| {
        snapshot.events.iter().any(|event| event.title == "after reconnect")
    }));

    // The fresh live handle does reach the new session.
    coordinator.set_paused(new_id, true).unwrap();
    let view = wait_for(&coordinator, &signal, "new session paused", |view| {
        view.profile(new_id).map_or(false, |p| p.paused)
    });
    assert!(view.profile(new_id).unwrap().paused);
    coordinator.shutdown();
    coordinator.join_owner();
}
// ---- tests: 401, 403 ----------------------------------------------------

#[test]
fn unauthorized_hides_the_account_and_stops_retries_until_a_new_login() {
    let dir = TestDir::new("unauthorized");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);

    fake.queue_report(ALICE_MAIN, Reply::Status(401));
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "401 hides the account", |view| {
        view.profile(id).map_or(false, |p| !p.authorized)
    });
    let profile = view.profile(id).unwrap();
    assert!(!profile.authorized);
    assert_eq!(profile.collections.len(), 2, "hidden collections keep their statuses");
    let main = collection(&view, id, ALICE_MAIN);
    assert_eq!(main.status, CollectionStatus::Unauthorized);
    assert!(main.snapshot.is_none(), "no snapshot or events after a 401");
    assert_eq!(main.last_success_at, Some(t0()), "the last success stays visible");
    assert_eq!(main.last_success_age, Some(Duration::ZERO));
    assert!(main.next_attempt_at.is_none(), "no retry is scheduled after a 401");
    assert_eq!(main.error, Some(CalendarError::Unauthorized));
    for item in &profile.collections {
        assert_eq!(item.status, CollectionStatus::Unauthorized);
        assert!(item.snapshot.is_none());
        assert!(item.next_attempt_at.is_none());
    }
    assert_eq!(profile.next_refresh_at, None);
    assert!(profile.retry_after_until.is_none());
    assert!(!profile.in_flight);
    let before = fake.total_requests();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(3600));
    assert_eq!(fake.total_requests(), before, "401 must stop automatic retries");
    coordinator.refresh_now(id).unwrap();
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.total_requests(), before, "manual retry must not bypass 401");

    // A new login restores access and the still-selected collection is refreshed.
    fake.set_events(ALICE_MAIN, &["after login"]);
    coordinator.login(creds(ALICE)).unwrap();
    let view = wait_for(&coordinator, &signal, "login after 401", |view| {
        view.profile(id).map_or(false, |p| {
            p.authorized
                && p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                    c.status == CollectionStatus::Ready
                        && c.snapshot.as_ref().map_or(false, |s| {
                            s.events.iter().any(|e| e.title == "after login")
                        })
                })
        })
    });
    assert!(view.profile(id).unwrap().collections.len() == 2);
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn forbidden_hides_only_that_collection_and_other_collections_keep_working() {
    let dir = TestDir::new("forbidden");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Main event"]);
    fake.set_events(ALICE_WORK, &["Work event"]);
    coordinator.login(creds(ALICE)).unwrap();
    let view = wait_for(&coordinator, &signal, "alice discovered", |view| {
        view.profiles
            .iter()
            .any(|p| p.key.login() == ALICE && p.collections.len() == 2)
    });
    let id = alice_id(&view);
    coordinator.set_selected(id, url(ALICE_MAIN), true).unwrap();
    coordinator.set_selected(id, url(ALICE_WORK), true).unwrap();
    wait_for(&coordinator, &signal, "both collections ready", |view| {
        view.profile(id).map_or(false, |p| {
            p.collections.iter().all(|c| c.status == CollectionStatus::Ready)
        })
    });

    fake.queue_report(ALICE_MAIN, Reply::Status(403));
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "403 on main", |view| {
        view.profile(id).map_or(false, |p| {
            !p.in_flight
                && p.next_refresh_at == Some(t0() + Duration::from_secs(300))
                && p.collection(&url(ALICE_MAIN))
                    .map_or(false, |c| c.status == CollectionStatus::Forbidden)
        })
    });
    let profile = view.profile(id).unwrap();
    assert!(profile.authorized, "403 is not an account-wide logout");
    let main = collection(&view, id, ALICE_MAIN);
    assert!(main.forbidden);
    assert!(main.snapshot.is_none());
    assert_eq!(main.error, Some(CalendarError::Forbidden));
    let work = collection(&view, id, ALICE_WORK);
    assert_eq!(work.status, CollectionStatus::Ready);
    assert_eq!(
        work.snapshot
            .as_ref()
            .unwrap()
            .events
            .iter()
            .map(|e| e.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Work event"]
    );
    assert_eq!(
        profile.next_refresh_at,
        Some(t0() + Duration::from_secs(300)),
        "the account is still scheduled after a collection-level 403"
    );

    // A later successful answer clears the prohibition of that collection.
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "403 healed by success", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                c.status == CollectionStatus::Ready && !c.forbidden && c.error.is_none()
            })
        })
    });
    assert!(collection(&view, id, ALICE_WORK).snapshot.is_some());
    coordinator.shutdown();
    coordinator.join_owner();
}

// ---- tests: crash recovery ---------------------------------------------

fn direct_discovery() -> YandexDiscovery {
    YandexDiscovery {
        principal: url(ALICE_PRINCIPAL),
        home_set: url(ALICE_HOME),
        calendars: vec![
            CalendarCollection {
                href: url(ALICE_MAIN),
                display_name: Some("Main".to_owned()),
            },
            CalendarCollection {
                href: url(ALICE_WORK),
                display_name: Some("Work".to_owned()),
            },
        ],
    }
}

fn direct_query(week: &CalendarWeek, titles: &[&str]) -> CalendarQueryResult {
    let start = week.start_utc() + chrono::Duration::hours(9);
    let events = titles
        .iter()
        .enumerate()
        .map(|(index, title)| CalendarEvent {
            uid: format!("direct-{index}"),
            recurrence_id: None,
            title: (*title).to_owned(),
            location: None,
            start,
            end: start + chrono::Duration::hours(1),
            all_day: false,
            start_date: None,
            end_date: None,
            transparent: false,
            tentative: false,
        })
        .collect();
    CalendarQueryResult {
        week: *week,
        events,
    }
}

#[test]
fn restart_after_an_interrupted_cycle_hides_the_cache_until_each_collection_is_checked() {
    let dir = TestDir::new("recovery");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let zone = current_zone();
    let week = *zone.calendar_week();
    {
        let mut vault = CalendarVault::open(&dir.vault_path(), fake.clone()).unwrap();
        let id = vault.login(creds(ALICE)).unwrap();
        let ticket = vault.begin_discovery(id, t0()).unwrap();
        vault
            .complete_discovery(ticket, Ok(direct_discovery()), t0())
            .unwrap();
        vault.set_week(id, &week).unwrap();
        vault.set_selected(id, &url(ALICE_MAIN), true).unwrap();
        vault.set_selected(id, &url(ALICE_WORK), true).unwrap();
        for (href, title) in [(ALICE_MAIN, "cached main"), (ALICE_WORK, "cached work")] {
            let ticket = vault.begin_refresh(id, &url(href), &week, t0()).unwrap();
            vault
                .complete(ticket, Ok(direct_query(&week, &[title])), t0())
                .unwrap();
        }
        // The process dies after begin: the mark is durable, the ticket is lost.
        let _ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week, t0()).unwrap();
    }

    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Events(vec!["fresh main".into()]))),
    );
    let gate2 = Gate::new();
    fake.queue_report(
        ALICE_WORK,
        Reply::Hold(gate2.clone(), Box::new(Reply::Events(vec!["fresh work".into()]))),
    );
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(zone.clone())).unwrap();
    let view = wait_for(&coordinator, &signal, "recovery in flight", |view| {
        view.profiles.iter().any(|p| {
            p.key.login() == ALICE
                && p.collection(&url(ALICE_MAIN))
                    .map_or(false, |c| c.status == CollectionStatus::InFlight)
        })
    });
    let profile = view.profiles.iter().find(|p| p.key.login() == ALICE).unwrap();
    assert!(profile.recovering);
    assert!(profile.authorized);
    assert!(collection(&view, profile.profile.unwrap(), ALICE_MAIN).snapshot.is_none());
    assert!(collection(&view, profile.profile.unwrap(), ALICE_WORK).snapshot.is_none());
    assert_eq!(profile.collections.len(), 2);
    let id = profile.profile.unwrap();

    gate.release();
    let view = wait_for(&coordinator, &signal, "first recovered collection", |view| {
        view.profile(id).map_or(false, |p| {
            p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                c.status == CollectionStatus::Ready
                    && c.snapshot.as_ref().map_or(false, |s| {
                        s.events.iter().any(|e| e.title == "fresh main")
                    })
            })
        })
    });
    assert!(
        collection(&view, id, ALICE_WORK).snapshot.is_none(),
        "the unverified collection stays hidden"
    );
    assert!(view.profile(id).unwrap().recovering);

    gate2.release();
    let view = wait_for(&coordinator, &signal, "recovery complete", |view| {
        view.profile(id).map_or(false, |p| {
            !p.recovering
                && p.collections
                    .iter()
                    .all(|c| c.status == CollectionStatus::Ready)
        })
    });
    assert!(view.profile(id).is_some());
    coordinator.shutdown();
    coordinator.join_owner();
}

// ---- tests: write failures ---------------------------------------------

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
fn a_failed_begin_sends_no_request_and_a_failed_save_never_counts_as_success() {
    let dir = TestDir::new("write-errors");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);

    // The unfinished mark cannot be written: no ticket, no network, no hang.
    let lock = lock_exclusively(&dir.vault_path());
    let before = fake.total_requests();
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "failed begin reported", |view| {
        view.profile(id)
            .map_or(false, |p| p.storage_error.is_some() && !p.in_flight)
    });
    assert_eq!(fake.total_requests(), before, "no request without a durable mark");
    let profile = view.profile(id).unwrap();
    assert_eq!(profile.storage_error, Some(StorageFailure::Begin));
    assert_eq!(
        profile.next_refresh_at,
        Some(t0() + Duration::from_secs(300)),
        "the coordinator must not hang after a failed begin"
    );
    assert_eq!(
        collection(&view, id, ALICE_MAIN)
            .snapshot
            .as_ref()
            .unwrap()
            .events
            .iter()
            .map(|e| e.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Initial"]
    );
    drop(lock);

    // A successful network result whose save fails must not be published.
    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(
            gate.clone(),
            Box::new(Reply::Events(vec!["new success".into()])),
        ),
    );
    let before_reports = fake.report_count(ALICE_MAIN);
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, before_reports + 1);
    wait_for(&coordinator, &signal, "in flight before failed save", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });
    let lock = lock_exclusively(&dir.vault_path());
    gate.release();
    let view = wait_for(&coordinator, &signal, "failed save reported", |view| {
        view.profile(id)
            .map_or(false, |p| p.storage_error.is_some() && !p.in_flight)
    });
    let main = collection(&view, id, ALICE_MAIN);
    assert_eq!(
        main.snapshot
            .as_ref()
            .unwrap()
            .events
            .iter()
            .map(|e| e.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Initial"],
        "an unsaved success is not a success"
    );
    assert_eq!(main.last_success_at, Some(t0()));
    assert!(view.profile(id).unwrap().storage_error.is_some());
    drop(lock);

    // Unlock: a manual refresh recovers and stores the new state.
    fake.set_events(ALICE_MAIN, &["after unlock"]);
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "recovered after write errors", |view| {
        view.profile(id).map_or(false, |p| {
            p.storage_error.is_none()
                && p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                    c.status == CollectionStatus::Ready
                        && c.snapshot.as_ref().map_or(false, |s| {
                            s.events.iter().any(|e| e.title == "after unlock")
                        })
                })
        })
    });
    assert!(view.profile(id).is_some());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn the_unfinished_mark_is_on_disk_while_the_request_is_in_flight() {
    let dir = TestDir::new("unfinished-disk");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);
    let before = fake.report_count(ALICE_MAIN);

    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Events(vec!["held".into()]))),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, before + 1);
    wait_for(&coordinator, &signal, "request in flight", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });

    let plaintext = super::dpapi::unprotect(&fs::read(dir.vault_path()).unwrap()).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&plaintext).unwrap();
    assert_eq!(envelope["profiles"][0]["unfinished"], serde_json::json!(true));

    gate.release();
    wait_for(&coordinator, &signal, "request completed", |view| {
        view.profile(id).map_or(false, |p| {
            !p.in_flight
                && p.collection(&url(ALICE_MAIN)).map_or(false, |c| {
                    c.snapshot.as_ref().map_or(false, |s| {
                        s.events.iter().any(|e| e.title == "held")
                    })
                })
        })
    });
    let plaintext = super::dpapi::unprotect(&fs::read(dir.vault_path()).unwrap()).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&plaintext).unwrap();
    assert_eq!(envelope["profiles"][0]["unfinished"], serde_json::json!(false));
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn the_view_debug_is_redacted_and_carries_no_credentials_or_event_text() {
    let dir = TestDir::new("redaction");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["SECRET-EVENT-TITLE-XYZ"]);
    let _ = alice_with_main(&coordinator, &signal);
    let view = coordinator.view();
    let text = format!("{:?}", view);
    let profile_text = format!("{:?}", view.profiles[0]);
    let collection_text = format!("{:?}", view.profiles[0].collections[0]);
    for forbidden in [
        "SECRET-EVENT-TITLE-XYZ",
        ALICE,
        PASSWORD,
        ALICE_MAIN,
        "calendars/",
    ] {
        assert!(!text.contains(forbidden), "view Debug leaked {forbidden}");
        assert!(!profile_text.contains(forbidden), "profile Debug leaked {forbidden}");
        assert!(!collection_text.contains(forbidden), "collection Debug leaked {forbidden}");
    }
    assert!(text.contains("CalendarView"), "the debug is still useful: {text}");
    assert!(profile_text.contains("ProfileView"), "{profile_text}");
    assert!(collection_text.contains("CollectionView"), "{collection_text}");
    coordinator.shutdown();
    coordinator.join_owner();
}


#[test]
fn shutdown_refuses_new_work_and_does_not_wait_for_a_blocked_transport() {
    let dir = TestDir::new("shutdown");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);
    let before = fake.report_count(ALICE_MAIN);

    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Events(vec!["never delivered".into()]))),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, before + 1);
    wait_for(&coordinator, &signal, "blocked worker", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });

    let started = Instant::now();
    coordinator.shutdown();
    coordinator.join_owner();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown waited for the blocked network worker"
    );
    assert!(matches!(
        coordinator.refresh_now(id),
        Err(CommandRejected::Stopped)
    ));
    assert!(matches!(coordinator.tick(), Err(CommandRejected::Stopped)));
    let version = coordinator.view().version;
    gate.release();
    thread::sleep(Duration::from_millis(50));
    assert_eq!(coordinator.view().version, version, "a stopped owner published");

    // The owner released the vault lock at exit; the unfinished mark is durable.
    let reopened = CalendarVault::open(&dir.vault_path(), fake.clone()).unwrap();
    assert_eq!(reopened.unfinished_profiles().len(), 1);
}


#[test]
fn discovery_401_keeps_collection_statuses_and_last_success_without_snapshot() {
    let dir = TestDir::new("discovery-401");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Main event"]);
    fake.set_events(ALICE_WORK, &["Work event"]);
    coordinator.login(creds(ALICE)).unwrap();
    let view = wait_for(&coordinator, &signal, "alice discovered", |view| {
        view.profiles
            .iter()
            .any(|p| p.key.login() == ALICE && p.collections.len() == 2)
    });
    let id = alice_id(&view);
    coordinator.set_selected(id, url(ALICE_MAIN), true).unwrap();
    coordinator.set_selected(id, url(ALICE_WORK), true).unwrap();
    wait_for(&coordinator, &signal, "both ready", |view| {
        view.profile(id).map_or(false, |p| {
            p.collections
                .iter()
                .all(|c| c.status == CollectionStatus::Ready)
        })
    });

    fake.queue_root(ALICE, Reply::Status(401));
    coordinator.refresh_now(id).unwrap();
    let view = wait_for(&coordinator, &signal, "discovery 401", |view| {
        view.profile(id).map_or(false, |p| !p.authorized)
    });
    let profile = view.profile(id).unwrap();
    assert_eq!(profile.collections.len(), 2, "the list survives a discovery 401");
    assert_eq!(profile.next_refresh_at, None);
    assert_eq!(profile.last_error, Some(CalendarError::Unauthorized));
    for item in &profile.collections {
        assert_eq!(item.status, CollectionStatus::Unauthorized);
        assert!(item.snapshot.is_none());
        assert!(item.next_attempt_at.is_none());
        assert_eq!(item.last_success_at, Some(t0()));
    }
    assert!(view.visible_calendar_collections().is_empty());

    let after_401 = fake.total_requests();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(3600));
    assert_eq!(fake.total_requests(), after_401, "no automatic retry after discovery 401");
    coordinator.refresh_now(id).unwrap();
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.total_requests(), after_401, "manual retry does not bypass discovery 401");
    let view = coordinator.view();
    assert!(!view.profile(id).unwrap().authorized);
    assert!(view.visible_calendar_collections().is_empty());
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn re_login_and_manual_retry_do_not_reset_the_account_backoff() {
    let dir = TestDir::new("relogin-backoff");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);

    // 503 without Retry-After: account delay one minute, level 1.
    fake.queue_report(ALICE_MAIN, Reply::Status(503));
    coordinator.refresh_now(id).unwrap();
    let deadline = t0() + Duration::from_secs(60);
    wait_for(&coordinator, &signal, "503 backoff", |view| {
        view.profile(id)
            .map_or(false, |profile| profile.retry_after_until == Some(deadline))
    });
    let before_requests = fake.total_requests();

    // Re-login of the same account must not clear the delay or the level.
    let before_version = coordinator.view().version;
    coordinator.login(creds(ALICE)).unwrap();
    coordinator.refresh_now(id).unwrap();
    coordinator.tick().unwrap();
    wait_for(&coordinator, &signal, "login processed", |view| {
        view.version > before_version
    });
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.total_requests(), before_requests, "re-login lifted the gate");
    let view = coordinator.view();
    assert_eq!(
        view.profile(id).unwrap().retry_after_until,
        Some(deadline),
        "re-login lost the deadline"
    );

    // Up to the deadline neither a tick nor a manual retry sends anything.
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(59));
    assert_eq!(fake.total_requests(), before_requests);
    coordinator.refresh_now(id).unwrap();
    thread::sleep(Duration::from_millis(30));
    assert_eq!(fake.total_requests(), before_requests);

    // Exactly one minute after the 503 the next 429 doubles the delay to 2 minutes.
    fake.queue_report(ALICE_MAIN, Reply::Status(429));
    tick_at(&coordinator, &signal, &clock, deadline);
    let second = deadline + Duration::from_secs(120);
    let view = wait_for(&coordinator, &signal, "second level backoff", |view| {
        view.profile(id)
            .map_or(false, |profile| profile.retry_after_until == Some(second))
    });
    assert_eq!(view.profile(id).unwrap().next_refresh_at, Some(second));
    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn after_stale_keeps_a_manual_relogin_while_paused_with_an_active_operation() {
    let dir = TestDir::new("stale-paused-relogin");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Initial"]);
    let id = alice_with_main(&coordinator, &signal);
    let base_reports = fake.report_count(ALICE_MAIN);

    let gate = Gate::new();
    fake.queue_report(
        ALICE_MAIN,
        Reply::Hold(gate.clone(), Box::new(Reply::Events(vec!["late".into()]))),
    );
    coordinator.refresh_now(id).unwrap();
    fake.wait_report_count(ALICE_MAIN, base_reports + 1);
    wait_for(&coordinator, &signal, "active operation", |view| {
        view.profile(id).map_or(false, |p| p.in_flight)
    });

    coordinator.set_paused(id, true).unwrap();
    wait_for(&coordinator, &signal, "paused with active op", |view| {
        view.profile(id)
            .map_or(false, |p| p.paused && p.next_refresh_at.is_none() && p.in_flight)
    });

    // Manual re-login of the same account while the old operation is active
    // bumps the access generation: the old answer will be stale.
    coordinator.login(creds(ALICE)).unwrap();
    wait_for(&coordinator, &signal, "relogin processed", |view| {
        view.profile(id).map_or(false, |p| {
            p.paused && p.next_refresh_at == Some(t0()) && p.in_flight
        })
    });
    assert_eq!(fake.report_count(ALICE_MAIN), base_reports + 1);

    gate.release();
    // after_stale must keep the manual re-login: one new cycle runs (although
    // the account is paused) and its report is the only new request.
    fake.wait_report_count(ALICE_MAIN, base_reports + 2);
    let view = wait_for(&coordinator, &signal, "relogin cycle", |view| {
        view.profile(id).map_or(false, |p| {
            p.paused && !p.in_flight && p.next_refresh_at.is_none()
        })
    });
    assert!(view.profile(id).unwrap().paused);
    assert_eq!(fake.report_count(ALICE_MAIN), base_reports + 2);

    // Pause still forbids automatic retries after the manual cycle.
    let after = fake.total_requests();
    tick_at(&coordinator, &signal, &clock, t0() + Duration::from_secs(300));
    assert_eq!(fake.total_requests(), after);
    coordinator.shutdown();
    coordinator.join_owner();
}

// ---- T-009: appearance through the coordinator view ------------------------

#[test]
fn appearance_is_confirmed_by_the_written_view_without_sync_work() {
    let dir = TestDir::new("appearance-view");
    let fake = FakeDav::new();
    let clock = ManualClock::new(t0());
    let signal = Signal::new();
    let coordinator = start_coordinator(&dir.vault_path(), &fake, &clock, &signal);
    coordinator.set_zone(Some(current_zone())).unwrap();
    fake.set_events(ALICE_MAIN, &["Hello"]);
    let id = alice_with_main(&coordinator, &signal);

    let before = coordinator.view();
    assert_eq!(before.appearance, CalendarAppearance::default());
    assert!(before.styles.is_empty());
    let principal = before.profile(id).unwrap().principal.clone().expect("bound principal");
    assert_eq!(principal, url(ALICE_PRINCIPAL));
    let reports_before = fake.report_count(ALICE_MAIN);

    let update = AppearanceUpdate {
        request: 1,
        appearance: CalendarAppearance {
            gap: 8,
            weekdays: WeekdaysPlacement::Outside,
        },
        collections: vec![CollectionAppearanceUpdate {
            profile: id,
            principal: Some(principal.clone()),
            href: url(ALICE_MAIN),
            visible: false,
            style: CalendarStyle::new([1, 2, 3], 8),
        }],
        google_collections: Vec::new(),
    };
    assert!(!update.matches_view(&before));
    coordinator.set_appearance(update.clone()).unwrap();
    let view = wait_for(&coordinator, &signal, "appearance view", |view| {
        update.matches_view(view)
    });
    assert!(update.matches_view(&view));
    assert_eq!(view.appearance.gap, 8);
    assert_eq!(view.appearance.weekdays, WeekdaysPlacement::Outside);
    let profile = view.profile(id).unwrap();
    assert_eq!(profile.principal.as_ref(), Some(&principal));
    let main = collection(&view, id, ALICE_MAIN);
    assert!(main.selected, "visibility is not subscription");
    assert!(!main.visible);
    assert_eq!(
        view.style_for(profile, main),
        CalendarStyle::new([1, 2, 3], 8)
    );
    // A pure display change must not queue a network refresh.
    assert_eq!(fake.report_count(ALICE_MAIN), reports_before);
    let receipt = view.appearance_receipt.as_ref().expect("request receipt");
    assert_eq!(receipt.request, 1);
    assert_eq!(receipt.outcome, Ok(()));

    // The receipt is carried through later unrelated view publications until
    // another appearance command replaces it.
    coordinator.tick().unwrap();
    let later = wait_for(&coordinator, &signal, "later publication", |next| {
        next.version > view.version
            && next
                .appearance_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.request == 1 && receipt.outcome == Ok(()))
    });
    assert_eq!(later.appearance.gap, 8);

    // A stale owner identity rejects the WHOLE update; the previous values and
    // the old saved view stay untouched and the notice is safe text.
    let bad = AppearanceUpdate {
        request: 2,
        appearance: CalendarAppearance {
            gap: 4,
            weekdays: WeekdaysPlacement::Inside,
        },
        collections: vec![CollectionAppearanceUpdate {
            profile: id,
            principal: Some(url(BOB_PRINCIPAL)),
            href: url(ALICE_MAIN),
            visible: true,
            style: CalendarStyle::new([9, 9, 9], 1),
        }],
        google_collections: Vec::new(),
    };
    coordinator.set_appearance(bad).unwrap();
    let refused = wait_for(&coordinator, &signal, "appearance refusal", |view| {
        view.appearance_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.request == 2)
    });
    let refused_receipt = refused.appearance_receipt.as_ref().unwrap();
    assert!(matches!(&refused_receipt.outcome, Err(text) if text.contains("сменил владельца")));
    let notice = refused.notice.as_ref().unwrap();
    assert!(notice.text.contains("сменил владельца"), "{}", notice.text);
    assert!(!notice.text.contains(ALICE));
    assert!(!notice.text.contains("caldav.yandex.ru"));
    assert_eq!(refused.appearance.gap, 8);
    let main = collection(&refused, id, ALICE_MAIN);
    assert!(main.selected);
    assert!(!main.visible);
    assert_eq!(
        refused.style_for(refused.profile(id).unwrap(), main),
        CalendarStyle::new([1, 2, 3], 8)
    );
    coordinator.shutdown();
    coordinator.join_owner();
}
