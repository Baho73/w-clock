//! Window-side connection between the ordinary W-Clock window and the
//! calendar coordinator (T-007).
//!
//! The UI thread never opens the vault, never builds the HTTPS transport and
//! never joins a calendar thread. A short-lived startup worker does all three
//! off the UI thread and publishes the coordinator handle under the same
//! mutex that gates notification delivery. Closing the window sets the closed
//! flag and drops the handle synchronously, so a notification that races with
//! window destruction can never reach the HWND; a startup that finishes late
//! is shut down immediately instead of being installed.
//!
//! Notifications are a coalesced pointer-free PostMessage: the message carries
//! only a version number, and the state is always read from the immutable
//! CalendarView. At most one message is pending; the newest notified version
//! is kept in the gate. If PostMessage fails (for example the thread message
//! queue is full) the pending version stays in the gate and the window's
//! watchdog calls `finish_notification` again. After handling a message the
//! window calls `finish_notification(applied)`, which re-posts when a newer
//! version arrived meanwhile. That closes the classic "notify after clear"
//! race: no wakeup is lost.
//!
//! The coordinator mailbox stays bounded (EVENT_QUEUE_CAPACITY): the window
//! methods report CommandRejected::Full and keep the desire in a small retry
//! slot that the watchdog drains later. They never block.
//!
//! T-008 (account dialog) can use `CalendarWindow::coordinator` and
//! `CalendarWindow::view`. T-010 (calendar tooltips) reads the projection and
//! its separate instance index from the single published frame in main.rs.
//! T-009: per-calendar styles and shared Paper options now travel inside the
//! immutable CalendarView; `default_calendar_style` is the fallback for a
//! collection with no saved style.

// START_MODULE_CONTRACT
//   PURPOSE: Connect the ordinary window to CalendarCoordinator: async vault/transport/coordinator start, coalesced pointer-free view notifications, non-blocking command enqueue with bounded-queue retry, synchronous close without joining a network thread.
//   SCOPE: Window-side bridge only: startup worker, notification gate (one pending message, latest version), Full/Stopped handling for set_zone/tick, close/detach, and the single provisional calendar ring style. No UI dialog, no tooltip, no storage or network implementation of its own.
//   DEPENDS: M-CALENDAR-SYNC (coordinator, vault, projection, zone), M-CALENDAR
//   LINKS: M-CALENDAR-SYNC, M-WINDOW, V-M-CALENDAR-SYNC
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   WM_CALENDAR_VIEW_CHANGED - window message (WM_APP + 0x107) with the latest version scalar, never a pointer.
//   CalendarWindow - handle to the window-side bridge: spawn/attach/close, view(), coordinator(), sync_zone(), tick(), notification gate methods, retry_pending().
//   default_calendar_style - fallback style for a calendar without a saved per-calendar style.
// END_MODULE_MAP

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use w_clock_calendar::{HttpsTransport, Limits, Transport};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::coordinator::{
    CalendarClock, CalendarCoordinator, CalendarView, CollectionView, CommandRejected,
    CoordinatorConfig, ProfileView, SystemCalendarClock, ViewNotify,
};
use super::projection::CalendarRingStyle;
use super::vault::{default_vault_path, CalendarVault};
use super::zone::{CalendarZone, CalendarZoneState};

/// Window message posted after the coordinator published a new view. WPARAM
/// is the latest version as a scalar; LPARAM is always zero. The handler must
/// treat it only as a hint and read the immutable view, because a coalesced
/// message may arrive after an even newer version was published.
pub const WM_CALENDAR_VIEW_CHANGED: u32 = 0x8000 + 0x107;

/// Fallback style of a calendar without a saved per-calendar style (T-009).
/// The immutable CalendarView now carries the persisted style and the shared
/// Paper options; this function stays the single default for that lookup.
pub fn default_calendar_style(
    _profile: &ProfileView,
    _collection: &CollectionView,
) -> CalendarRingStyle {
    CalendarRingStyle::new(
        super::appearance::DEFAULT_CALENDAR_COLOR,
        super::appearance::DEFAULT_CALENDAR_THICKNESS,
    )
}

type Poster = dyn Fn(isize, u64) -> bool + Send + Sync;

struct Inner {
    hwnd: isize,
    closed: bool,
    posted: bool,
    /// Newest version the coordinator has announced (coalesced).
    pending: u64,
    post_failures: u64,
    posts: u64,
    coordinator: Option<Arc<CalendarCoordinator>>,
    startup_error: Option<String>,
    /// Desired zone that could not be queued because the mailbox was full.
    zone_retry: Option<Option<CalendarZone>>,
    /// Zone request already queued but not yet reflected by the coordinator view.
    zone_requested: Option<Option<CalendarZone>>,
    tick_retry: bool,
    wake_retry: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    post: Arc<Poster>,
}

impl Shared {
    fn new(post: Arc<Poster>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                hwnd: 0,
                closed: false,
                posted: false,
                pending: 0,
                post_failures: 0,
                posts: 0,
                coordinator: None,
                startup_error: None,
                zone_retry: None,
                zone_requested: None,
                tick_retry: false,
                wake_retry: false,
            }),
            post,
        }
    }

    /// Try to put the one allowed message into the window queue. Must be
    /// called with `inner` locked. A failed PostMessage leaves `posted` false
    /// so the watchdog/next notification retries with the still pending
    /// newest version (no lost wakeup).
    fn try_post_locked(&self, inner: &mut Inner) {
        if inner.closed || inner.posted || inner.hwnd == 0 || inner.pending == 0 {
            return;
        }
        inner.posted = true;
        if (self.post)(inner.hwnd, inner.pending) {
            inner.posts += 1;
        } else {
            inner.posted = false;
            inner.post_failures += 1;
        }
    }

    fn notify(&self, version: u64) {
        let mut inner = self.inner.lock().unwrap();
        inner.pending = inner.pending.max(version);
        self.try_post_locked(&mut inner);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }
}

fn post_message(hwnd: isize, version: u64) -> bool {
    if hwnd == 0 {
        return false;
    }
    let ok = unsafe {
        PostMessageW(
            hwnd as windows_sys::Win32::Foundation::HWND,
            WM_CALENDAR_VIEW_CHANGED,
            version as usize,
            0,
        )
    };
    ok != 0
}

/// Same zone binding: both absent, or the same deterministic version.
fn same_zone(left: &Option<CalendarZone>, right: &Option<CalendarZone>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.version() == right.version(),
        (None, None) => true,
        _ => false,
    }
}

/// Window-side handle of the calendar bridge. It is intentionally not Clone:
/// dropping this handle is the ownership signal that closes delivery.
pub struct CalendarWindow {
    shared: Arc<Shared>,
}

impl CalendarWindow {
    /// Production start: resolves the separate vault path and builds the HTTPS
    /// transport inside the worker, never on the UI thread. `--demo` never
    /// calls this at all.
    pub fn spawn_for_user() -> Self {
        match default_vault_path() {
            Some(path) => Self::spawn_default(path),
            None => Self::unavailable(
                "не удалось определить путь хранилища календарей (%LOCALAPPDATA%)",
            ),
        }
    }

    /// Start the background worker that builds HttpsTransport, opens the vault
    /// and starts the coordinator. Returns immediately.
    pub fn spawn_default(vault_path: PathBuf) -> Self {
        Self::spawn_inner(vault_path, None, Arc::new(SystemCalendarClock))
    }

    /// Test seam: the transport is already built by the caller (local fixture
    /// only). All other work still happens in the startup worker.
    pub fn spawn_with_transport(
        vault_path: PathBuf,
        transport: Arc<dyn Transport>,
        clock: Arc<dyn CalendarClock>,
    ) -> Self {
        Self::spawn_inner(vault_path, Some(transport), clock)
    }

    fn spawn_inner(
        vault_path: PathBuf,
        transport: Option<Arc<dyn Transport>>,
        clock: Arc<dyn CalendarClock>,
    ) -> Self {
        STARTUPS.with(|counter| counter.set(counter.get() + 1));
        let shared = Arc::new(Shared::new(Arc::new(post_message as fn(isize, u64) -> bool)));
        let worker = shared.clone();
        let spawned = thread::Builder::new()
            .name("w-clock-calendar-start".to_owned())
            .spawn(move || start_worker(worker, vault_path, transport, clock));
        if spawned.is_err() {
            shared.lock().startup_error =
                Some("не удалось запустить фоновую инициализацию календарей".to_owned());
        }
        CalendarWindow { shared }
    }

    /// A handle that reports a startup failure without starting anything.
    pub fn unavailable(message: impl Into<String>) -> Self {
        let shared = Arc::new(Shared::new(Arc::new(post_message as fn(isize, u64) -> bool)));
        shared.lock().startup_error = Some(message.into());
        CalendarWindow { shared }
    }

    /// Attach the real window handle. Until then notifications are remembered
    /// in the gate but not posted. Returns false when already closed.
    pub fn attach(&self, hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
        let mut inner = self.shared.lock();
        if inner.closed {
            return false;
        }
        inner.hwnd = hwnd as isize;
        self.shared.try_post_locked(&mut inner);
        true
    }

    /// Synchronously stop delivery to the HWND and shut the coordinator down.
    /// After this returns no notification can be posted to this window: the
    /// closed flag, the handle and the coordinator are changed under the same
    /// mutex the notification path uses. Never joins an owner or a worker.
    pub fn close(&self) {
        let coordinator = {
            let mut inner = self.shared.lock();
            if inner.closed {
                return;
            }
            inner.closed = true;
            inner.hwnd = 0;
            inner.posted = false;
            inner.zone_retry = None;
            inner.zone_requested = None;
            inner.tick_retry = false;
            inner.coordinator.take()
        };
        if let Some(coordinator) = coordinator {
            coordinator.shutdown();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.shared.lock().closed
    }

    pub fn is_ready(&self) -> bool {
        self.shared.lock().coordinator.is_some()
    }

    pub fn startup_error(&self) -> Option<String> {
        self.shared.lock().startup_error.clone()
    }

    /// The immutable last view, if the coordinator already exists.
    pub fn view(&self) -> Option<Arc<CalendarView>> {
        let coordinator = self.shared.lock().coordinator.clone()?;
        Some(coordinator.view())
    }

    /// The coordinator handle for the future account dialog (T-008).
    pub fn coordinator(&self) -> Option<Arc<CalendarCoordinator>> {
        self.shared.lock().coordinator.clone()
    }

    /// Gate statistics for tests: (posted messages, failed PostMessage calls).
    pub fn post_stats(&self) -> (u64, u64) {
        let inner = self.shared.lock();
        (inner.posts, inner.post_failures)
    }

    /// Newest version announced to the gate (coalesced, not yet necessarily
    /// handled). A diagnostic/test seam; the window reads the immutable view.
    pub fn pending_version(&self) -> u64 {
        self.shared.lock().pending
    }

    /// Clear the single-message flag and return the newest announced version.
    /// Called by the window message handler before it reads the view.
    pub fn acknowledge_notification(&self) -> u64 {
        let mut inner = self.shared.lock();
        inner.posted = false;
        inner.pending
    }

    /// Called after the handler handled `handled`: re-post only for a
    /// version that was announced meanwhile, i.e. one that is strictly newer
    /// than everything already attempted (successfully published or not).
    /// Handled is not the same as published: a failed attempt passes its
    /// version here so the same error is not re-posted in a loop.
    pub fn finish_notification(&self, handled: u64) {
        let mut inner = self.shared.lock();
        if inner.pending > handled {
            self.shared.try_post_locked(&mut inner);
        }
    }

    /// Tell the coordinator which verified week the window is showing, or
    /// `None` when the zone binding is not trustworthy. Never blocks: a full
    /// mailbox is remembered and retried by `retry_pending`.
    pub fn sync_zone(&self, state: &CalendarZoneState) {
        let Some(coordinator) = self.coordinator() else {
            return;
        };
        let desired: Option<CalendarZone> = match state {
            Ok(zone) => Some(zone.clone()),
            Err(_) => None,
        };
        let bound = coordinator.view().zone.clone();
        let mut inner = self.shared.lock();
        // The view caught up with the last accepted request.
        if inner
            .zone_requested
            .as_ref()
            .is_some_and(|requested| same_zone(requested, &bound))
        {
            inner.zone_requested = None;
        }
        // The newest intent always supersedes an older refused retry. Keeping
        // it would let the watchdog install a zone the UI already left.
        if inner
            .zone_retry
            .as_ref()
            .is_some_and(|retry| !same_zone(retry, &desired))
        {
            inner.zone_retry = None;
        }
        // What the coordinator will have after the commands it has already
        // accepted? A return to the currently bound zone while another
        // command is still queued must be sent again after that command.
        let expected = inner
            .zone_requested
            .clone()
            .unwrap_or_else(|| bound.clone());
        if same_zone(&expected, &desired) {
            // The latest intent is already the accepted (or bound) value:
            // forget any older refused retry and do not send a duplicate.
            inner.zone_retry = None;
            return;
        }
        match coordinator.set_zone(desired.clone()) {
            Ok(()) => {
                inner.zone_requested = Some(desired);
                inner.zone_retry = None;
            }
            Err(CommandRejected::Full) => {
                inner.zone_retry = Some(desired);
            }
            Err(CommandRejected::Stopped) => {}
        }
    }

    /// Tell the coordinator that time may have advanced (timer, wake, date or
    /// zone message). Non-blocking; a full mailbox is retried by the watchdog.
    pub fn tick(&self) {
        let Some(coordinator) = self.coordinator() else {
            return;
        };
        match coordinator.tick() {
            Ok(()) => self.shared.lock().tick_retry = false,
            Err(CommandRejected::Full) => self.shared.lock().tick_retry = true,
            Err(CommandRejected::Stopped) => {}
        }
    }

    /// Resume after sleep or a system time/setting change: an outstanding
    /// calendar or token-refresh answer becomes stale and due accounts are
    /// scheduled at once. Non-blocking; a full mailbox is retried by the
    /// watchdog through the same retry slot as `tick`.
    pub fn wake(&self) {
        let Some(coordinator) = self.coordinator() else {
            return;
        };
        match coordinator.wake() {
            Ok(()) => self.shared.lock().wake_retry = false,
            Err(CommandRejected::Full) => self.shared.lock().wake_retry = true,
            Err(CommandRejected::Stopped) => {}
        }
    }

    /// Drain the small retry slots after a bounded-queue refusal. Called from
    /// the watchdog timer on the UI thread; it only tries non-blocking sends.
    pub fn retry_pending(&self) {
        let Some(coordinator) = self.coordinator() else {
            return;
        };
        let (tick_retry, wake_retry, zone_retry) = {
            let mut inner = self.shared.lock();
            (inner.tick_retry, inner.wake_retry, inner.zone_retry.take())
        };
        if tick_retry {
            match coordinator.tick() {
                Ok(()) => self.shared.lock().tick_retry = false,
                Err(CommandRejected::Full) => self.shared.lock().tick_retry = true,
                Err(CommandRejected::Stopped) => {}
            }
        }
        if wake_retry {
            match coordinator.wake() {
                Ok(()) => self.shared.lock().wake_retry = false,
                Err(CommandRejected::Full) => self.shared.lock().wake_retry = true,
                Err(CommandRejected::Stopped) => {}
            }
        }
        let Some(desired) = zone_retry else {
            return;
        };
        let bound = coordinator.view().zone.clone();
        let mut inner = self.shared.lock();
        if inner
            .zone_requested
            .as_ref()
            .is_some_and(|requested| same_zone(requested, &bound))
        {
            inner.zone_requested = None;
        }
        // The retry is the last intent. It is redundant when the bound view
        // or an accepted request already means the same zone (and must not
        // resurrect a zone superseded by a later sync_zone call).
        let expected = inner
            .zone_requested
            .clone()
            .unwrap_or_else(|| bound.clone());
        if same_zone(&expected, &desired) {
            return;
        }
        match coordinator.set_zone(desired.clone()) {
            Ok(()) => inner.zone_requested = Some(desired),
            Err(CommandRejected::Full) => inner.zone_retry = Some(desired),
            Err(CommandRejected::Stopped) => {}
        }
    }
}

impl Drop for CalendarWindow {
    fn drop(&mut self) {
        self.close();
    }
}

thread_local! {
    /// Per-thread count of CalendarWindow workers started. Test evidence that
    /// --demo never initializes the calendar side; thread-local so unrelated
    /// tests running in parallel cannot disturb it.
    static STARTUPS: Cell<usize> = const { Cell::new(0) };
}

/// Number of CalendarWindow workers started on this thread (test evidence
/// that --demo never initializes the calendar side).
pub fn startups() -> usize {
    STARTUPS.with(|counter| counter.get())
}

fn start_worker(
    shared: Arc<Shared>,
    vault_path: PathBuf,
    transport: Option<Arc<dyn Transport>>,
    clock: Arc<dyn CalendarClock>,
) {
    // The production path (no injected Yandex transport) also gets the real
    // Google adapter. It is lazy: no client file is read and no socket or
    // browser is opened here; only a later Google command/refresh does that.
    let production = transport.is_none();
    let google: Option<Arc<dyn super::coordinator::GoogleSync>> = if production {
        Some(Arc::new(crate::google::GoogleAdapter::lazy()))
    } else {
        None
    };
    let transport: Arc<dyn Transport> = match transport {
        Some(transport) => transport,
        None => match HttpsTransport::new(Limits::default()) {
            Ok(transport) => Arc::new(transport),
            Err(error) => {
                shared.lock().startup_error =
                    Some(format!("не удалось создать защищённый транспорт: {error}"));
                return;
            }
        },
    };
    let vault = match CalendarVault::open(vault_path, transport) {
        Ok(vault) => vault,
        Err(error) => {
            shared.lock().startup_error =
                Some(format!("не удалось открыть хранилище календарей: {error}"));
            return;
        }
    };
    let weak = Arc::downgrade(&shared);
    let notify: ViewNotify = Arc::new(move |version| {
        if let Some(shared) = weak.upgrade() {
            shared.notify(version);
        }
    });
    let coordinator = Arc::new(CalendarCoordinator::start_with(
        vault,
        CoordinatorConfig {
            clock,
            notify: Some(notify),
            google,
        },
    ));
    let version = coordinator.version();
    let mut inner = shared.lock();
    if inner.closed {
        drop(inner);
        coordinator.shutdown();
        return;
    }
    inner.coordinator = Some(coordinator);
    inner.pending = inner.pending.max(version);
    shared.try_post_locked(&mut inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Condvar;
    use std::time::{Duration, Instant, SystemTime};

    use w_clock_calendar::{Credentials, HttpResponse, TransportError};

    use crate::calendar_sync::zone::{CalendarZoneCache, WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "w-clock-window-{}-{}-{}",
                label,
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("test dir");
            Self(path)
        }

        fn vault_path(&self) -> PathBuf {
            self.0.join("calendar-vault.bin")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct NoopTransport;

    impl Transport for NoopTransport {
        fn send(
            &self,
            _request: &w_clock_calendar::HttpRequest,
        ) -> Result<HttpResponse, TransportError> {
            Err(TransportError::Other)
        }
    }

    fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn window_with_poster(
        post: Arc<dyn Fn(isize, u64) -> bool + Send + Sync>,
    ) -> CalendarWindow {
        CalendarWindow {
            shared: Arc::new(Shared::new(post)),
        }
    }

    #[test]
    fn notifications_are_coalesced_and_a_newer_version_is_never_lost() {
        let calls: Arc<Mutex<Vec<(isize, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_in_post = calls.clone();
        let w = window_with_poster(Arc::new(move |hwnd, version| {
            calls_in_post.lock().unwrap().push((hwnd, version));
            true
        }));
        assert!(w.attach(1 as *mut std::ffi::c_void));
        w.shared.notify(5);
        assert_eq!(*calls.lock().unwrap(), vec![(1, 5)]);
        // Two more versions while the message is pending are coalesced into
        // the one pending message and keep the newest version in the gate.
        w.shared.notify(6);
        w.shared.notify(7);
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(w.acknowledge_notification(), 7);
        // The handler applied an older view: a newer version is re-posted.
        w.finish_notification(5);
        assert_eq!(calls.lock().unwrap().len(), 2);
        assert_eq!(calls.lock().unwrap()[1], (1, 7));
        assert_eq!(w.acknowledge_notification(), 7);
        w.finish_notification(7);
        assert_eq!(calls.lock().unwrap().len(), 2, "fully handled version re-posts");
    }

    #[test]
    fn a_failed_post_message_keeps_the_version_and_retries() {
        let calls: Arc<Mutex<Vec<(isize, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let ok = Arc::new(AtomicBool::new(false));
        let calls_in_post = calls.clone();
        let ok_in_post = ok.clone();
        let w = window_with_poster(Arc::new(move |hwnd, version| {
            calls_in_post.lock().unwrap().push((hwnd, version));
            ok_in_post.load(Ordering::SeqCst)
        }));
        w.attach(2 as *mut std::ffi::c_void);
        w.shared.notify(9);
        assert_eq!(w.post_stats(), (0, 1));
        // The failed message left the gate open with the newest version; the
        // watchdog retry (finish_notification) posts it again.
        ok.store(true, Ordering::SeqCst);
        w.finish_notification(8);
        assert_eq!(w.post_stats(), (1, 1));
        assert_eq!(*calls.lock().unwrap(), vec![(2, 9), (2, 9)]);

        // After close the gate never posts again, even with pending versions.
        w.close();
        assert!(w.acknowledge_notification() == 9);
        w.shared.notify(10);
        w.finish_notification(0);
        assert_eq!(w.post_stats(), (1, 1));
    }

    #[test]
    fn a_notification_before_attach_is_posted_when_the_window_exists() {
        let calls: Arc<Mutex<Vec<(isize, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_in_post = calls.clone();
        let w = window_with_poster(Arc::new(move |hwnd, version| {
            calls_in_post.lock().unwrap().push((hwnd, version));
            true
        }));
        w.shared.notify(4);
        assert!(calls.lock().unwrap().is_empty());
        w.attach(3 as *mut std::ffi::c_void);
        assert_eq!(*calls.lock().unwrap(), vec![(3, 4)]);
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

    /// Clock that blocks the coordinator start worker on its very first now()
    /// (the start_with initial sample runs before the worker thread exists).
    struct FirstClock {
        gate: Arc<Gate>,
        entered: AtomicUsize,
        armed: AtomicBool,
    }

    impl CalendarClock for FirstClock {
        fn now(&self) -> SystemTime {
            if self.armed.load(Ordering::SeqCst) {
                self.entered.fetch_add(1, Ordering::SeqCst);
                self.gate.wait();
            }
            SystemTime::UNIX_EPOCH
        }
    }

    #[test]
    fn a_startup_that_finishes_after_close_is_shut_down_and_never_posts() {
        let dir = TestDir::new("late-start");
        let gate = Gate::new();
        let clock = Arc::new(FirstClock {
            gate: gate.clone(),
            entered: AtomicUsize::new(0),
            armed: AtomicBool::new(true),
        });
        let w = CalendarWindow::spawn_with_transport(
            dir.vault_path(),
            Arc::new(NoopTransport),
            clock.clone(),
        );
        wait_until(|| clock.entered.load(Ordering::SeqCst) > 0, "start worker blocked");
        assert!(w.attach(1 as *mut std::ffi::c_void));
        let started = Instant::now();
        w.close();
        assert!(started.elapsed() < Duration::from_secs(1), "close joined startup");
        assert!(w.is_closed());
        gate.release();
        // The late worker must not install the coordinator and must not post.
        thread::sleep(Duration::from_millis(200));
        assert!(!w.is_ready(), "a coordinator appeared after close");
        assert_eq!(w.post_stats(), (0, 0));
        assert!(w.view().is_none());
        // It shut the coordinator down, so the exclusive vault lock is free.
        wait_until(
            || CalendarVault::open(dir.vault_path(), Arc::new(NoopTransport)).is_ok(),
            "vault lock released after late start",
        );
    }

    struct BlockingTransport {
        sends: AtomicUsize,
        gate: Arc<Gate>,
    }

    impl Transport for BlockingTransport {
        fn send(
            &self,
            _request: &w_clock_calendar::HttpRequest,
        ) -> Result<HttpResponse, TransportError> {
            self.sends.fetch_add(1, Ordering::SeqCst);
            self.gate.wait();
            Err(TransportError::Other)
        }
    }

    struct MoscowProbe;

    impl WindowsTimeZoneProbe for MoscowProbe {
        fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> {
            Ok(WindowsZoneKey::new("Russian Standard Time", false))
        }

        fn offset_minutes_at(&self, _utc_minute: i64) -> Option<i32> {
            Some(180)
        }
    }

    fn moscow_zone_for(
        year: u16,
        month: u8,
        day: u8,
    ) -> crate::calendar_sync::zone::CalendarZone {
        CalendarZoneCache::new()
            .update(&MoscowProbe, w_clock::schedule::Date::new(year, month, day).unwrap())
            .expect("Moscow week verifies")
    }

    fn moscow_zone() -> crate::calendar_sync::zone::CalendarZone {
        moscow_zone_for(2026, 12, 28)
    }

    #[test]
    fn no_accounts_means_no_network_and_close_during_a_blocked_request_is_immediate() {
        let dir = TestDir::new("delay-close");
        let gate = Gate::new();
        let transport = Arc::new(BlockingTransport {
            sends: AtomicUsize::new(0),
            gate: gate.clone(),
        });
        let w = CalendarWindow::spawn_with_transport(
            dir.vault_path(),
            transport.clone(),
            Arc::new(SystemCalendarClock),
        );
        wait_until(|| w.is_ready(), "coordinator ready");
        // An empty vault has no profiles: the coordinator must not touch the
        // transport at all. Prove it served a real wake-up/publish loop by
        // waiting for the version bump, then check the transport counter.
        let before = w.view().unwrap().version;
        w.tick();
        wait_until(
            || w.view().unwrap().version > before,
            "coordinator processed a tick with an empty vault",
        );
        assert_eq!(transport.sends.load(Ordering::SeqCst), 0);

        // Without a verified zone the coordinator refuses to fetch; give it
        // the deterministic Moscow week, wait for its view to bind it, then a
        // manual login wakes a real request held in the fake transport.
        w.sync_zone(&Ok(moscow_zone()));
        wait_until(
            || w.view().map_or(false, |view| view.zone.is_some()),
            "zone bound in the view",
        );
        w.coordinator()
            .unwrap()
            .login(Credentials::new("alice@example.test", "fake-app-password").unwrap())
            .unwrap();
        wait_until(
            || transport.sends.load(Ordering::SeqCst) == 1,
            "blocked discovery request",
        );
        let started = Instant::now();
        w.close();
        assert!(started.elapsed() < Duration::from_secs(1), "close waited for network");
        assert!(w.is_closed());
        assert!(!w.is_ready());
        assert!(w.view().is_none());
        gate.release();
        wait_until(
            || CalendarVault::open(dir.vault_path(), Arc::new(NoopTransport)).is_ok(),
            "vault lock released after network shutdown",
        );
    }

    #[test]
    fn a_full_mailbox_is_remembered_and_retried_by_the_watchdog() {
        let dir = TestDir::new("mailbox-full");
        let gate = Gate::new();
        let clock = Arc::new(FirstClock {
            gate: gate.clone(),
            entered: AtomicUsize::new(0),
            armed: AtomicBool::new(false),
        });
        let w = CalendarWindow::spawn_with_transport(
            dir.vault_path(),
            Arc::new(NoopTransport),
            clock.clone(),
        );
        wait_until(|| w.is_ready(), "coordinator ready");

        // Block the owner inside its clock sample after one wake, then fill
        // the bounded mailbox so every further tick is refused as Full.
        clock.armed.store(true, Ordering::SeqCst);
        w.tick();
        wait_until(|| clock.entered.load(Ordering::SeqCst) > 0, "owner blocked in clock");
        for _ in 0..(super::super::coordinator::EVENT_QUEUE_CAPACITY + 8) {
            w.tick();
        }
        assert!(w.shared.lock().tick_retry, "Full refusal was not remembered");
        gate.release();
        // The watchdog retry keeps trying until the owner drains the mailbox.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            w.retry_pending();
            if !w.shared.lock().tick_retry {
                break;
            }
            assert!(Instant::now() < deadline, "Full tick was never retried");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!w.shared.lock().tick_retry);
        w.close();
    }

    #[test]
    fn an_untrusted_zone_clears_the_bound_zone_and_binds_it_again() {
        let dir = TestDir::new("zone-none");
        let w = CalendarWindow::spawn_with_transport(
            dir.vault_path(),
            Arc::new(NoopTransport),
            Arc::new(SystemCalendarClock),
        );
        wait_until(|| w.is_ready(), "coordinator ready");
        w.sync_zone(&Ok(moscow_zone()));
        wait_until(
            || w.view().map_or(false, |view| view.zone.is_some()),
            "zone bound",
        );
        let untrusted: CalendarZoneState = Err(
            crate::calendar_sync::zone::ZoneUnavailable::frame_offset_unconfirmed(0, 0),
        );
        w.sync_zone(&untrusted);
        wait_until(
            || w.view().map_or(false, |view| view.zone.is_none()),
            "zone cleared after an untrusted frame",
        );
        w.sync_zone(&Ok(moscow_zone()));
        wait_until(
            || w.view().map_or(false, |view| view.zone.is_some()),
            "zone bound again",
        );
        w.close();
    }

    #[test]
    fn the_newest_zone_intent_beats_a_refused_retry_and_a_queued_request() {
        use crate::calendar_sync::coordinator::EVENT_QUEUE_CAPACITY;
        let dir = TestDir::new("zone-full");
        let gate = Gate::new();
        let clock = Arc::new(FirstClock {
            gate: gate.clone(),
            entered: AtomicUsize::new(0),
            armed: AtomicBool::new(false),
        });
        let w = CalendarWindow::spawn_with_transport(
            dir.vault_path(),
            Arc::new(NoopTransport),
            clock.clone(),
        );
        wait_until(|| w.is_ready(), "coordinator ready");
        wait_until(|| w.view().map_or(false, |v| v.version >= 2), "first publish");

        let zone_b = moscow_zone_for(2026, 12, 28);
        let zone_c = moscow_zone_for(2027, 1, 4);
        assert_ne!(zone_b.version(), zone_c.version());

        // Block the owner inside its clock sample and use the bounded mailbox
        // as a deterministic queue: B accepted, C refused (Full). Returning to
        // B must discard the stale C retry, not leave it for the watchdog.
        clock.armed.store(true, Ordering::SeqCst);
        w.tick();
        wait_until(|| clock.entered.load(Ordering::SeqCst) > 0, "owner blocked");

        w.sync_zone(&Ok(zone_b.clone()));
        assert_eq!(
            w.shared.lock().zone_requested.clone().unwrap().unwrap().version(),
            zone_b.version()
        );
        let coordinator = w.coordinator().unwrap();
        let mut full = false;
        for _ in 0..(EVENT_QUEUE_CAPACITY + 1) {
            if coordinator.tick() == Err(CommandRejected::Full) {
                full = true;
                break;
            }
        }
        assert!(full, "the mailbox never became full");
        w.sync_zone(&Ok(zone_c.clone()));
        {
            let inner = w.shared.lock();
            assert!(
                inner
                    .zone_retry
                    .as_ref()
                    .and_then(|zone| zone.as_ref())
                    .is_some_and(|zone| zone.version() == zone_c.version()),
                "C was not remembered as the refused retry"
            );
        }
        w.sync_zone(&Ok(zone_b.clone()));
        assert!(
            w.shared.lock().zone_retry.is_none(),
            "the stale C retry survived the newest intent B"
        );
        w.retry_pending(); // must not resurrect C
        gate.release();
        wait_until(
            || {
                w.view().map_or(false, |view| {
                    view.zone
                        .as_ref()
                        .is_some_and(|zone| zone.version() == zone_b.version())
                })
            },
            "zone B bound",
        );
        w.retry_pending();
        thread::sleep(Duration::from_millis(20));
        assert_eq!(
            w.view().unwrap().zone.as_ref().unwrap().version(),
            zone_b.version(),
            "the watchdog installed the stale zone C"
        );

        // Return to the currently bound zone B while C has already been
        // accepted: C is still ahead in the mailbox, so B must be sent again
        // after it instead of trusting the old bound value.
        w.sync_zone(&Ok(zone_b.clone())); // let the caught-up view clear zone_requested
        w.sync_zone(&Ok(zone_c.clone()));
        {
            let inner = w.shared.lock();
            assert!(inner
                .zone_requested
                .as_ref()
                .and_then(|zone| zone.as_ref())
                .is_some_and(|zone| zone.version() == zone_c.version()));
        }
        let before = w.view().unwrap().version;
        w.sync_zone(&Ok(zone_b.clone()));
        {
            let inner = w.shared.lock();
            assert!(
                inner
                    .zone_requested
                    .as_ref()
                    .and_then(|zone| zone.as_ref())
                    .is_some_and(|zone| zone.version() == zone_b.version()),
                "the queued C was not followed by the newest intent B"
            );
        }
        wait_until(
            || {
                w.view().map_or(false, |view| {
                    view.version > before
                        && view
                            .zone
                            .as_ref()
                            .is_some_and(|zone| zone.version() == zone_b.version())
                })
            },
            "the bound zone returned to B after the queued C",
        );
        w.close();
    }

    #[test]
    fn unavailable_reports_its_safe_message_without_starting_anything() {
        let before = startups();
        let w = CalendarWindow::unavailable("тест: хранилище недоступно");
        assert_eq!(startups(), before);
        assert_eq!(w.startup_error().as_deref(), Some("тест: хранилище недоступно"));
        assert!(!w.is_ready());
        assert!(w.view().is_none());
    }

    #[test]
    fn a_full_mailbox_remembers_a_refused_wake_and_the_watchdog_retries_it() {
        let dir = TestDir::new("wake-mailbox-full");
        let gate = Gate::new();
        let clock = Arc::new(FirstClock {
            gate: gate.clone(),
            entered: AtomicUsize::new(0),
            armed: AtomicBool::new(false),
        });
        let w = CalendarWindow::spawn_with_transport(
            dir.vault_path(),
            Arc::new(NoopTransport),
            clock.clone(),
        );
        wait_until(|| w.is_ready(), "coordinator ready");
        clock.armed.store(true, Ordering::SeqCst);
        w.tick();
        wait_until(|| clock.entered.load(Ordering::SeqCst) > 0, "owner blocked in clock");
        for _ in 0..(super::super::coordinator::EVENT_QUEUE_CAPACITY + 8) {
            w.tick();
        }
        w.wake();
        assert!(w.shared.lock().wake_retry, "a refused wake was not remembered");
        gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            w.retry_pending();
            if !w.shared.lock().wake_retry {
                break;
            }
            assert!(Instant::now() < deadline, "the refused wake was never retried");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!w.shared.lock().wake_retry);
        w.close();
    }
}
