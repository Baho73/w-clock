//! Deterministic, window-free tests of the calendar account dialog model:
//! local fixtures only (hand-built CalendarView values and a recording
//! CalendarCommands fake). No network, no real profiles, no window creation.

use super::*;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use w_clock::schedule::Date as ScheduleDate;
use w_clock_calendar::{
    CalendarError, CalendarStore, Credentials, HttpRequest, HttpResponse, ProfileId,
    Transport, TransportError, UrlRejection,
};

use crate::calendar_sync::appearance::{AppearanceReceipt, CalendarStyle};
use crate::calendar_sync::coordinator::{
    CalendarView, CollectionStatus, CollectionView, CommandRejected, GoogleAccountError,
    GoogleAccountView, GoogleCalendarView, GoogleLoginView, ProfileView, SnapshotView, StorageFailure,
    ViewNotice,
};
use crate::calendar_sync::google_store::GoogleAuthState;
use crate::calendar_sync::identity::{
    CalendarCollectionKey, CalendarCollectionTarget, CalendarSession, GoogleAccountKey,
    GoogleCalendarId, GoogleSub, SessionGeneration,
};
use crate::calendar_sync::zone::{
    CalendarZone, CalendarZoneCache, WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable,
};
use crate::google::{GoogleCalendarError, GoogleClientConfigError, GoogleLoginError};

// ---- local fixtures -------------------------------------------------------

struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Other)
    }
}

fn t0() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn url(path: &str) -> Url {
    Url::parse(&format!("https://caldav.yandex.ru/calendars/{path}")).unwrap()
}

/// Realistic but local ProfileIds: minted by CalendarStore::login without a
/// single transport call (the store's login is a pure in-memory operation).
fn ids(logins: &[&str]) -> Vec<ProfileId> {
    let mut store = CalendarStore::new(Arc::new(NoTransport));
    for login in logins {
        store
            .login(Credentials::new(*login, "fixture-password-not-a-secret").unwrap());
    }
    let out = store.profiles();
    for (index, login) in logins.iter().enumerate() {
        assert_eq!(store.profile_login(out[index]).unwrap(), *login);
    }
    out
}


/// The same login after logout gets a fresh ProfileId in a fresh store.
fn relogin_profile_id(login: &str) -> ProfileId {
    let mut store = CalendarStore::new(Arc::new(NoTransport));
    let first = store.login(Credentials::new(login, "fixture-app-password-not-a-secret").unwrap());
    assert!(store.logout(first));
    let second = store.login(Credentials::new(login, "fixture-app-password-not-a-secret").unwrap());
    assert_ne!(first, second, "re-login must get a new in-memory ProfileId");
    second
}

fn collection(href: &str, name: Option<&str>, selected: bool) -> CollectionView {
    CollectionView {
        href: url(href),
        display_name: name.map(str::to_owned),
        selected,
        visible: selected,
        forbidden: false,
        status: if selected {
            CollectionStatus::Ready
        } else {
            CollectionStatus::NotSelected
        },
        last_attempt_at: Some(t0()),
        last_success_at: if selected { Some(t0()) } else { None },
        last_success_age: if selected {
            Some(Duration::from_secs(300))
        } else {
            None
        },
        error: None,
        next_attempt_at: if selected {
            Some(t0() + Duration::from_secs(240))
        } else {
            None
        },
        snapshot: None,
    }
}

fn profile(id: ProfileId, login: &str) -> ProfileView {
    let local = login.split('@').next().unwrap_or("account").to_owned();
    let main = format!("{local}/main/");
    let work = format!("{local}/work/");
    ProfileView {
        key: ProfileKey::yandex(login),
        profile: Some(id),
        principal: Some(
            Url::parse(&format!("https://caldav.yandex.ru/principals/{local}/"))
                .expect("a fixture principal URL"),
        ),
        paused: false,
        interval_minutes: 5,
        deleting: false,
        authorized: true,
        recovering: false,
        in_flight: false,
        next_refresh_at: Some(t0() + Duration::from_secs(240)),
        retry_after_until: None,
        last_attempt_at: Some(t0()),
        last_error: None,
        storage_error: None,
        collections: vec![
            collection(&main, Some("Основной"), true),
            collection(&work, Some("Работа"), false),
        ],
    }
}

fn view_of(profiles: Vec<ProfileView>) -> CalendarView {
    CalendarView {
        version: 1,
        sampled_at: t0(),
        zone: None,
        appearance: crate::calendar_sync::appearance::CalendarAppearance::default(),
        styles: Vec::new(),
        appearance_receipt: None,
        profiles,
        google_accounts: Vec::new(),
        notice: None,
    }
}

// ---- T-007 Google fixtures (all local; sub values are opaque test strings) --

fn gkey(sub: &str) -> GoogleAccountKey {
    GoogleAccountKey::new(GoogleSub::new(sub).expect("opaque google sub fixture"))
}

fn gcal_id(id: &str) -> GoogleCalendarId {
    GoogleCalendarId::new(id).expect("opaque google calendar id fixture")
}

fn gcalendar(id: &str, name: Option<&str>, selected: bool) -> GoogleCalendarView {
    GoogleCalendarView {
        calendar_id: gcal_id(id),
        display_name: name.map(str::to_owned),
        primary: id == "primary-id",
        selected,
        visible: selected,
        week: None,
        instances: Arc::from(Vec::new()),
        status: if selected {
            CollectionStatus::Ready
        } else {
            CollectionStatus::NotSelected
        },
        last_attempt_at: Some(t0()),
        last_success_at: if selected { Some(t0()) } else { None },
        last_success_age: if selected { Some(Duration::from_secs(300)) } else { None },
        error: None,
        next_attempt_at: if selected {
            Some(t0() + Duration::from_secs(240))
        } else {
            None
        },
    }
}

fn gaccount(sub: &str, generation: u64) -> GoogleAccountView {
    GoogleAccountView {
        account: gkey(sub),
        session: SessionGeneration::new(generation),
        calendars: vec![
            gcalendar("primary-id", Some("Основной"), true),
            gcalendar("work-id", Some("Работа"), false),
        ],
        auth_state: GoogleAuthState::Active,
        paused: false,
        interval_minutes: 5,
        deleting: false,
        in_flight: false,
        last_attempt_at: Some(t0()),
        last_full_success: Some(t0()),
        last_full_success_age: Some(Duration::from_secs(300)),
        next_refresh_at: Some(t0() + Duration::from_secs(240)),
        retry_after_until: None,
        error: None,
        storage_error: None,
    }
}

fn google_view_of(accounts: Vec<GoogleAccountView>) -> CalendarView {
    let mut view = view_of(Vec::new());
    view.google_accounts = accounts;
    view
}

fn google_view_one() -> CalendarView {
    google_view_of(vec![gaccount("google-sub-A", 1)])
}

#[derive(Default)]
struct Records {
    calls: RefCell<Vec<String>>,
    reject: Option<CommandRejected>,
    appearance_updates: RefCell<Vec<AppearanceUpdate>>,
    // ---- T-007 Google seam ------------------------------------------------
    google_view: RefCell<GoogleLoginView>,
    google_attempts: Cell<u64>,
    google_start_error: Option<GoogleLoginStartError>,
    /// None = cancel accepted (the default); Some(value) = handle.cancel()
    /// reports whether the attempt was already committing.
    google_cancel_accept: Cell<Option<bool>>,
    /// One flag per started attempt: true means handle.cancel() was called.
    google_cancel_called: RefCell<Vec<Rc<Cell<bool>>>>,
    google_reauth_sessions: RefCell<Vec<CalendarSession>>,
    google_targets: RefCell<Vec<CalendarCollectionTarget>>,
}

impl Records {
    fn new() -> Self {
        Self::default()
    }
    fn rejecting(reject: CommandRejected) -> Self {
        Self {
            reject: Some(reject),
            ..Self::default()
        }
    }
    fn appearance_updates(&self) -> Vec<AppearanceUpdate> {
        self.appearance_updates.borrow().clone()
    }
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

impl CalendarCommands for Records {
    fn login(&self, credentials: Credentials) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        // Credentials' own Debug is redacted; evidence that it is prepared.
        self.calls.borrow_mut().push(format!("login({credentials:?})"));
        Ok(())
    }
    fn disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!("disconnect({})", key.login()));
        Ok(())
    }
    fn retry_disconnect(&self, key: ProfileKey) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls
            .borrow_mut()
            .push(format!("retry_disconnect({})", key.login()));
        Ok(())
    }
    fn set_paused(&self, profile: ProfileId, paused: bool) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls
            .borrow_mut()
            .push(format!("paused({}:{paused})", profile.get()));
        Ok(())
    }
    fn set_interval_minutes(
        &self,
        profile: ProfileId,
        minutes: u32,
    ) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls
            .borrow_mut()
            .push(format!("interval({}:{minutes})", profile.get()));
        Ok(())
    }
    fn set_selected(
        &self,
        profile: ProfileId,
        href: Url,
        selected: bool,
    ) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!(
            "selected({}:{}:{selected})",
            profile.get(),
            href.path()
        ));
        Ok(())
    }
    fn set_appearance(&self, update: AppearanceUpdate) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!(
            "appearance(gap={};rows={})",
            update.appearance.gap,
            update.collections.len()
        ));
        self.appearance_updates.borrow_mut().push(update);
        Ok(())
    }
    fn refresh_now(&self, profile: ProfileId) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!("refresh({})", profile.get()));
        Ok(())
    }
    fn retry_now(&self, profile: ProfileId) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!("retry({})", profile.get()));
        Ok(())
    }

    fn google_login_start(&self) -> Result<GoogleLoginStart, GoogleLoginStartError> {
        if let Some(error) = self.google_start_error {
            return Err(error);
        }
        let attempt = self.google_attempts.get() + 1;
        self.google_attempts.set(attempt);
        self.calls.borrow_mut().push(format!("google_login_start({attempt})"));
        let called = Rc::new(Cell::new(false));
        self.google_cancel_called.borrow_mut().push(called.clone());
        let accept = self.google_cancel_accept.get().unwrap_or(true);
        Ok(GoogleLoginStart::new(attempt, move || {
            called.set(true);
            accept
        }))
    }

    fn google_reauth_start(
        &self,
        session: CalendarSession,
    ) -> Result<GoogleLoginStart, GoogleLoginStartError> {
        if let Some(error) = self.google_start_error {
            return Err(error);
        }
        let attempt = self.google_attempts.get() + 1;
        self.google_attempts.set(attempt);
        self.google_reauth_sessions.borrow_mut().push(session.clone());
        self.calls
            .borrow_mut()
            .push(format!("google_reauth_start({}:gen{}:{attempt})", session.generation.get(), session.generation.get()));
        let called = Rc::new(Cell::new(false));
        self.google_cancel_called.borrow_mut().push(called.clone());
        let accept = self.google_cancel_accept.get().unwrap_or(true);
        Ok(GoogleLoginStart::new(attempt, move || {
            called.set(true);
            accept
        }))
    }

    fn google_login_view(&self) -> GoogleLoginView {
        self.google_view.borrow().clone()
    }

    fn google_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!(
            "google_disconnect(gen{})",
            session.generation.get()
        ));
        Ok(())
    }

    fn google_retry_disconnect(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!(
            "google_retry_disconnect(gen{})",
            session.generation.get()
        ));
        Ok(())
    }

    fn google_set_paused(
        &self,
        session: CalendarSession,
        paused: bool,
    ) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls
            .borrow_mut()
            .push(format!("google_paused(gen{}:{paused})", session.generation.get()));
        Ok(())
    }

    fn google_set_interval_minutes(
        &self,
        session: CalendarSession,
        minutes: u32,
    ) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls.borrow_mut().push(format!(
            "google_interval(gen{}:{minutes})",
            session.generation.get()
        ));
        Ok(())
    }

    fn google_set_selected(
        &self,
        target: CalendarCollectionTarget,
        selected: bool,
    ) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls
            .borrow_mut()
            .push(format!("google_selected(gen{}:{selected})", target.session.generation.get()));
        self.google_targets.borrow_mut().push(target);
        Ok(())
    }

    fn google_refresh_now(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls
            .borrow_mut()
            .push(format!("google_refresh(gen{})", session.generation.get()));
        Ok(())
    }

    fn google_retry_now(&self, session: CalendarSession) -> Result<(), CommandRejected> {
        if let Some(reject) = self.reject {
            return Err(reject);
        }
        self.calls
            .borrow_mut()
            .push(format!("google_retry(gen{})", session.generation.get()));
        Ok(())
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

fn moscow_zone() -> CalendarZone {
    CalendarZoneCache::new()
        .update(&MoscowProbe, ScheduleDate::new(2027, 1, 4).unwrap())
        .expect("Moscow week verifies on this Windows")
}

// ---- credentials and interval validation ----------------------------------

#[test]
fn full_domain_login_is_accepted_and_short_or_broken_addresses_are_rejected() {
    assert!(validate_credentials("alice@yandex.ru", "app-password").is_ok());
    // A custom domain is a first-class login, not only yandex.ru.
    assert!(validate_credentials("  user@company.example  ", "app-password").is_ok());

    for bad in ["", "   ", "alice", "alice@", "@yandex.ru", "a@b@c.ru", "a b@c.ru", "a@b:c.ru"] {
        let error = validate_credentials(bad, "app-password").unwrap_err();
        assert!(
            error.contains("полный адрес") || error.contains("адрес"),
            "unexpected text for {bad:?}: {error}"
        );
        assert!(!error.contains("app-password"));
    }
    let empty_password = validate_credentials("alice@yandex.ru", "").unwrap_err();
    assert!(empty_password.contains("пароль приложения «Календарь»"));
    assert!(empty_password.contains("не основной пароль"));
    assert!(!empty_password.contains("app-password"));
}

#[test]
fn hint_mentions_yandex_id_application_password_and_main_password_ban() {
    let error = validate_credentials("alice@yandex.ru", "").unwrap_err();
    assert!(error.contains("Яндекс ID") || error.contains("«Календарь»"));
    assert!(error.contains("не основной пароль"));
}

#[test]
fn interval_text_accepts_one_minute_to_one_day_and_rejects_everything_else() {
    assert_eq!(parse_interval("1").unwrap(), 1);
    assert_eq!(parse_interval(" 5 ").unwrap(), 5);
    assert_eq!(parse_interval("1440").unwrap(), 1440);
    for bad in ["", "0", "1441", "-5", "abc", "5.0", "1e3", "99999999999999999999"] {
        assert!(parse_interval(bad).is_err(), "accepted {bad:?}");
    }
    assert!(parse_interval("0").unwrap_err().contains("от 1 до 1440"));
}

// ---- deterministic age / deadline formatting ------------------------------

#[test]
fn age_and_deadline_text_is_deterministic() {
    assert_eq!(format_age(Duration::from_secs(0)), "меньше минуты");
    assert_eq!(format_age(Duration::from_secs(59)), "меньше минуты");
    assert_eq!(format_age(Duration::from_secs(60)), "1 мин");
    assert_eq!(format_age(Duration::from_secs(3599)), "59 мин");
    assert_eq!(format_age(Duration::from_secs(3600)), "1 ч");
    assert_eq!(format_age(Duration::from_secs(5400)), "1 ч 30 мин");
    assert_eq!(format_age(Duration::from_secs(86_400)), "1 дн");
    assert_eq!(format_age(Duration::from_secs(90_000)), "1 дн 1 ч");

    assert_eq!(relative_deadline(t0() + Duration::from_secs(1), t0()), "через 1 мин");
    assert_eq!(relative_deadline(t0() + Duration::from_secs(59), t0()), "через 1 мин");
    assert_eq!(relative_deadline(t0() + Duration::from_secs(60), t0()), "через 1 мин");
    assert_eq!(relative_deadline(t0() + Duration::from_secs(61), t0()), "через 2 мин");
    assert_eq!(relative_deadline(t0() + Duration::from_secs(3600), t0()), "через 1 ч");
    assert_eq!(relative_deadline(t0() + Duration::from_secs(5400), t0()), "через 1 ч 30 мин");
    assert_eq!(relative_deadline(t0(), t0()), "уже сейчас");
    assert_eq!(relative_deadline(t0() - Duration::from_secs(1), t0()), "уже сейчас");

    assert_eq!(format_utc_time(t0()), format_utc_time(t0()));
    assert!(format_utc_time(t0()).ends_with(" UTC"));
}

// ---- rows and details ------------------------------------------------------

#[test]
fn collection_row_shows_status_last_success_age_error_and_retry() {
    let mut main = collection("alice/main/", Some("Основной"), true);
    let row = collection_row(&main, t0());
    assert!(row.starts_with("✓ Основной — готов"), "{row}");
    assert!(row.contains("успех: "), "{row}");
    assert!(row.contains("(5 мин назад)"), "{row}");
    assert!(row.contains("срок повтора: через 4 мин"), "{row}");
    assert!(!row.contains('\n'));

    main.status = CollectionStatus::Failed;
    main.error = Some(CalendarError::RateLimited { status: 429, retry_after: None });
    main.last_success_age = Some(Duration::from_secs(3600));
    let row = collection_row(&main, t0());
    assert!(row.contains("ошибка обновления"), "{row}");
    assert!(row.contains("ограничил частоту запросов (HTTP 429)"), "{row}");
    assert!(row.contains("(1 ч назад)"), "{row}");
    assert!(row.contains("срок повтора: через 4 мин"), "{row}");

    let unselected = collection("alice/work/", Some("Работа"), false);
    let row = collection_row(&unselected, t0());
    assert!(row.starts_with("○ Работа — не подключён"), "{row}");
    assert!(!row.contains("срок повтора"), "{row}");
}

#[test]
fn collection_row_flattens_control_characters_and_bounds_the_name() {
    let mut value = collection("alice/main/", Some("Странное\u{0}имя\nстрока\tтаблица"), true);
    let row = collection_row(&value, t0());
    assert!(!row.contains('\n') && !row.contains('\0') && !row.contains('\t'), "{row}");
    assert!(row.contains("Странное имя строка таблица"), "{row}");

    value.display_name = None;
    assert!(collection_row(&value, t0()).contains("(без названия)"));
    value.display_name = Some("   \n  ".to_owned());
    assert!(collection_row(&value, t0()).contains("(без названия)"));

    let long = "я".repeat(200);
    value.display_name = Some(long);
    let row = collection_row(&value, t0());
    assert!(row.contains('…'), "{row}");
    let cleaned = clean_collection_name(value.display_name.as_deref());
    assert_eq!(cleaned.chars().count(), 81);
}

#[test]
fn account_row_shows_pause_401_deletion_and_storage_failure() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    assert!(account_row(&p, t0()).contains("интервал 5 мин"));

    p.paused = true;
    assert!(account_row(&p, t0()).contains("пауза"));
    p.paused = false;

    p.authorized = false;
    p.last_error = Some(CalendarError::Unauthorized);
    assert!(account_row(&p, t0()).contains("нужен повторный вход (401)"));

    p.authorized = true;
    p.last_error = Some(CalendarError::Transport(TransportError::Timeout));
    assert!(account_row(&p, t0()).contains("Яндекс не ответил вовремя"));

    p.last_error = None;
    p.storage_error = Some(StorageFailure::Save);
    assert!(account_row(&p, t0()).contains("ошибка записи хранилища"));

    p.storage_error = None;
    p.deleting = true;
    p.profile = None;
    let row = account_row(&p, t0());
    assert!(row.contains("удаление не завершено"), "{row}");
    assert!(row.contains("Повторить отключение"), "{row}");
}

#[test]
fn account_details_lists_interval_attempt_next_refresh_limit_error_and_storage() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    let text = account_details(&p, t0());
    assert!(text.contains("Аккаунт: alice@example.test"));
    assert!(text.contains("Интервал: 5 мин"));
    assert!(text.contains("Подписок: 1 из 2"));
    assert!(text.contains("Последняя попытка: "));
    assert!(text.contains("Следующее обновление: через 4 мин"));
    assert!(text.contains("Состояние: автообновление включено"));

    p.paused = true;
    p.next_refresh_at = None;
    let text = account_details(&p, t0());
    assert!(text.contains("пауза"));
    assert!(text.contains("не запланировано"));

    p.paused = false;
    p.retry_after_until = Some(t0() + Duration::from_secs(600));
    p.last_error = Some(CalendarError::RateLimited { status: 503, retry_after: None });
    p.storage_error = Some(StorageFailure::Begin);
    p.recovering = true;
    let text = account_details(&p, t0());
    assert!(text.contains("Ограничение запросов: повтор не раньше, чем через 10 мин"), "{text}");
    assert!(text.contains("ограничил частоту запросов (HTTP 503)"), "{text}");
    assert!(text.contains("Ошибка записи: не удалось записать отметку"), "{text}");
    assert!(text.contains("перепроверяются"), "{text}");

    p.authorized = false;
    p.last_error = Some(CalendarError::Unauthorized);
    let text = account_details(&p, t0());
    assert!(text.contains("нужен повторный вход (401)"), "{text}");
    assert!(text.contains("Автообновление остановлено до входа"), "{text}");
}

#[test]
fn storage_alert_collects_view_notice_and_per_account_storage_failures() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    let mut v = view_of(vec![p.clone()]);
    assert!(storage_alert(&v).is_none());

    v.notice = Some(crate::calendar_sync::coordinator::ViewNotice {
        at: t0(),
        text: "Не удалось записать хранилище календарей.".to_owned(),
    });
    let alert = storage_alert(&v).unwrap();
    assert!(alert.contains("Сообщение хранилища календарей:"));
    assert!(alert.contains("Не удалось записать"));

    p.storage_error = Some(StorageFailure::Save);
    v.profiles = vec![p];
    let alert = storage_alert(&v).unwrap();
    assert!(alert.contains("alice@example.test"));
    assert!(alert.contains("новый успех не подтверждён"));
}

#[test]
fn zone_text_shows_the_verified_zone_and_explains_a_hidden_projection() {
    let mut v = view_of(Vec::new());
    v.zone = Some(moscow_zone());
    let text = zone_text(&v, None);
    assert!(text.contains("Часовой пояс:"), "{text}");
    assert!(text.contains("Russian Standard Time"), "{text}");
    assert!(text.contains("Europe/Moscow"), "{text}");
    assert!(text.contains("04.01.2027"), "{text}");

    v.zone = None;
    let hidden = zone_text(&v, Some("ICU не нашёл соответствие зоны"));
    assert!(hidden.contains("не подтверждён"), "{hidden}");
    assert!(hidden.contains("ICU не нашёл соответствие"), "{hidden}");
    assert!(hidden.contains("расписания не затронуты"), "{hidden}");
    assert!(zone_text(&v, None).contains("не подтверждён"));
}

#[test]
fn calendar_error_messages_are_safe_and_never_echo_credentials() {
    let errors = [
        CalendarError::InvalidCredentials,
        CalendarError::InvalidUrl(UrlRejection::Host),
        CalendarError::Transport(TransportError::Timeout),
        CalendarError::Transport(TransportError::Tls),
        CalendarError::Transport(TransportError::ResponseTooLarge { limit: 1 }),
        CalendarError::RedirectBlocked { status: 301 },
        CalendarError::Unauthorized,
        CalendarError::Forbidden,
        CalendarError::NotFound,
        CalendarError::RateLimited { status: 429, retry_after: None },
        CalendarError::UnexpectedStatus { status: 512 },
        CalendarError::XmlMalformed,
        CalendarError::XmlDtdForbidden,
        CalendarError::XmlTooComplex,
        CalendarError::NotMultistatus,
        CalendarError::MissingPrincipal,
        CalendarError::MissingCalendarHomeSet,
        CalendarError::InvalidDavResponse("href"),
        CalendarError::IncompleteResponse("expand"),
        CalendarError::InvalidCalendar("tz"),
        CalendarError::InvalidWeek,
    ];
    for error in errors {
        let text = describe_calendar_error(&error);
        assert!(!text.is_empty());
        assert!(!text.contains("app-password"), "{text}");
        assert!(!text.contains("alice@example.test"), "{text}");
        assert!(!text.contains("caldav.yandex.ru"), "{text}");
        assert!(!text.contains('\n'), "{text}");
    }
}

#[test]
fn rejection_text_names_the_bounded_queue_and_stop_states() {
    assert!(rejection_text(CommandRejected::Full).contains("переполнена"));
    assert!(rejection_text(CommandRejected::Stopped).contains("остановлены"));
}

// ---- state transitions -----------------------------------------------------

#[test]
fn login_validation_failure_sends_nothing_and_does_not_ask_to_clear_the_password() {
    let id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::new();
    let mut state = DialogState::default();

    let attempt = state.attempt_login(&records, &v, "alice", "app-password");
    assert!(matches!(attempt, LoginAttempt::Invalid(_)));
    assert!(!attempt.clears_password());
    assert!(records.calls().is_empty());
    assert!(state.notice().as_ref().unwrap().text.contains("полный адрес"));
    let attempt = state.attempt_login(&records, &v, "alice@example.test", "");
    assert!(matches!(attempt, LoginAttempt::Invalid(_)));
    assert!(records.calls().is_empty());
    assert!(state.notice().as_ref().unwrap().text.contains("пароль приложения"));
}

#[test]
fn login_accepts_a_domain_address_and_clears_the_password_only_when_queued() {
    let v = view_of(Vec::new());
    let records = Records::new();
    let mut state = DialogState::default();

    let attempt = state.attempt_login(&records, &v, " User@Company.Example ", "app-password");
    match &attempt {
        LoginAttempt::Queued(key) => assert_eq!(key.login(), "user@company.example"),
        other => panic!("expected Queued, got {other:?}"),
    }
    assert!(attempt.clears_password());
    assert_eq!(records.calls().len(), 1);
    assert_eq!(records.calls()[0], "login(Credentials(<redacted>))");
    assert_eq!(state.selected_account.as_ref().unwrap().login(), "user@company.example");
    let notice = state.notice().unwrap();
    assert_eq!(notice.level, NoticeLevel::Info);
    assert!(notice.text.contains("поставлена в очередь"), "{}", notice.text);
    assert!(!notice.text.contains("Вход выполнен"));
}

#[test]
fn a_repeated_login_selects_the_same_stable_key_and_never_adds_a_second_identity() {
    let id = ids(&["alice@company.example"])[0];
    let v = view_of(vec![profile(id, "alice@company.example")]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@company.example"));

    // Different letter case and surrounding blanks normalize to the same key.
    let first = state.attempt_login(&records, &v, " ALICE@Company.Example ", "app-password");
    let key = match &first {
        LoginAttempt::Queued(key) => key.clone(),
        other => panic!("expected Queued, got {other:?}"),
    };
    assert_eq!(key, ProfileKey::yandex("alice@company.example"));
    assert_eq!(v.profiles.len(), 1);
    assert_eq!(records.calls().len(), 1);
    assert_eq!(key, v.profiles[0].key);
}

#[test]
fn login_queue_wording_is_neutral_and_a_moved_attempt_clock_is_not_a_receipt() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    let mut v = view_of(vec![p.clone()]);
    let records = Records::new();
    let mut state = DialogState::default();
    let attempt = state.attempt_login(&records, &v, "alice@example.test", "app-password");
    assert!(matches!(attempt, LoginAttempt::Queued(_)));
    let queue_text = state.notice().as_ref().unwrap().text.clone();
    assert!(queue_text.contains("поставлена в очередь"), "{queue_text}");
    assert!(!queue_text.contains("принял"), "{queue_text}");
    assert!(!queue_text.contains("Вход выполнен"), "{queue_text}");

    // A later view with a moved attempt clock and a failed REPORT of ONE
    // collection is not a verdict about the password: no receipt appears.
    p.last_attempt_at = Some(t0() + Duration::from_secs(30));
    p.collections[0].error = Some(CalendarError::Transport(TransportError::Timeout));
    p.collections[0].status = CollectionStatus::Failed;
    v.profiles = vec![p.clone()];
    assert!(state.observe(&v).is_none());
    assert_eq!(state.notice().as_ref().unwrap().text, queue_text);
    assert!(!state.notice().as_ref().unwrap().text.contains("Вход выполнен"));
    assert!(collection_row(&v.profiles[0].collections[0], v.sampled_at).contains("ошибка"));
}

#[test]
fn a_401_and_a_storage_refusal_are_factual_states_not_password_verdicts() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    let mut v = view_of(vec![p.clone()]);
    let records = Records::new();
    let mut state = DialogState::default();
    let _ = state.attempt_login(&records, &v, "alice@example.test", "app-password");
    let queue_text = state.notice().as_ref().unwrap().text.clone();

    p.authorized = false;
    p.last_error = Some(CalendarError::Unauthorized);
    v.profiles = vec![p.clone()];
    assert!(state.observe(&v).is_none());
    assert_eq!(state.notice().as_ref().unwrap().text, queue_text);
    let details = account_details(&v.profiles[0], v.sampled_at);
    assert!(details.contains("401"), "{details}");
    assert!(account_row(&v.profiles[0], v.sampled_at).contains("401"));

    // vault.login refused: the old profile is still there and the view
    // carries the storage notice. Its future auto cycle is not a receipt.
    let mut old = profile(id, "alice@example.test");
    old.last_attempt_at = Some(t0() + Duration::from_secs(90));
    let mut v2 = view_of(vec![old]);
    v2.notice = Some(ViewNotice {
        at: t0(),
        text: "Хранилище календарей: Профиль календаря не найден.".to_owned(),
    });
    assert!(state.observe(&v2).is_none());
    assert_eq!(state.notice().as_ref().unwrap().text, queue_text);
    let alert = storage_alert(&v2).unwrap();
    assert!(alert.contains("Хранилище календарей"), "{alert}");
    assert!(!alert.contains("принял"));
}

#[test]
fn queue_refusal_is_shown_and_leaves_the_pending_state_unchanged() {
    let id = ids(&["alice@example.test"])[0];
    let mut v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::rejecting(CommandRejected::Full);
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));

    let attempt = state.attempt_login(&records, &v, "alice@example.test", "app-password");
    assert_eq!(attempt, LoginAttempt::Rejected(CommandRejected::Full));
    assert!(!attempt.clears_password());
    assert!(state.notice().as_ref().unwrap().text.contains("переполнена"));

    let notice = state.refresh_now(&records, &v);
    assert_eq!(notice.level, NoticeLevel::Error);
    assert!(notice.text.contains("переполнена"));

    // A full mailbox must not let the dialog pretend a command was accepted.
    let notice = state.set_paused(&records, &v, true);
    assert!(notice.text.contains("переполнена"));
    assert_eq!(state.pending_disconnect, None);
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    let notice = state.request_disconnect(&records, &v);
    assert!(notice.text.contains("переполнена"));
    assert!(state.pending_disconnect.is_none());
    v.profiles[0].paused = false;
}

#[test]
fn pause_interval_and_subscription_reach_the_selected_account_and_collection() {
    let all = ids(&["alice@example.test", "bob@example.test"]);
    let mut alice = profile(all[0], "alice@example.test");
    alice.collections[0].href = url("alice/main/");
    alice.collections[1].href = url("alice/work/");
    let mut bob = profile(all[1], "bob@example.test");
    bob.collections[0].href = url("bob/main/");
    bob.collections[1].href = url("bob/work/");
    let v = view_of(vec![alice.clone(), bob.clone()]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));

    state.set_paused(&records, &v, true);
    state.set_interval(&records, &v, "7");
    state.selected_calendar = Some(url("alice/work/"));
    state.set_selected(&records, &v, true);
    let calls = records.calls();
    assert_eq!(
        calls,
        vec![
            format!("paused({}:true)", all[0].get()),
            format!("interval({}:7)", all[0].get()),
            format!("selected({}:{}:true)", all[0].get(), url("alice/work/").path()),
        ]
    );

    // Switching the selected account redirects the next command to bob only.
    state.selected_account = Some(ProfileKey::yandex("bob@example.test"));
    state.selected_calendar = Some(url("bob/main/"));
    state.set_paused(&records, &v, true);
    assert_eq!(records.calls().last().unwrap(), &format!("paused({}:true)", all[1].get()));

    // Invalid interval text never reaches the coordinator.
    let before = records.calls().len();
    let notice = state.set_interval(&records, &v, "0");
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(notice.text.contains("от 1 до 1440"));
    assert_eq!(records.calls().len(), before);

    // A stale selected_calendar that belongs to alice is not applied to bob.
    state.selected_calendar = Some(url("alice/work/"));
    let notice = state.set_selected(&records, &v, true);
    assert!(notice.text.contains("выберите календарь"));
    assert_eq!(records.calls().len(), before);
}

#[test]
fn refresh_and_retry_are_manual_and_do_not_bypass_401_or_retry_after() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    let v = view_of(vec![p.clone()]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));

    state.refresh_now(&records, &v);
    state.retry_now(&records, &v);
    assert_eq!(
        records.calls(),
        vec![format!("refresh({})", id.get()), format!("retry({})", id.get())]
    );

    // The coordinator still holds the gate: the dialog only reports it.
    p.retry_after_until = Some(t0() + Duration::from_secs(600));
    let v = view_of(vec![p.clone()]);
    let notice = state.refresh_now(&records, &v);
    assert!(notice.text.contains("через 10 мин"), "{}", notice.text);
    assert_eq!(records.calls().len(), 3, "manual refresh is still sent; coordinator enforces the gate");

    // 401 stops a manual attempt before the mailbox.
    p.authorized = false;
    p.last_error = Some(CalendarError::Unauthorized);
    let v = view_of(vec![p]);
    let notice = state.refresh_now(&records, &v);
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(notice.text.contains("401"), "{}", notice.text);
    assert_eq!(records.calls().len(), 3);
}

#[test]
fn pause_is_still_a_stored_flag_and_manual_refresh_mentions_pause() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    p.paused = true;
    p.next_refresh_at = None;
    let v = view_of(vec![p]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    let notice = state.refresh_now(&records, &v);
    assert!(notice.text.contains("Пауза не мешает"), "{}", notice.text);
    assert_eq!(records.calls().len(), 1);
}

#[test]
fn disconnect_is_confirmed_only_after_a_recorded_view_without_the_account() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    let mut v = view_of(vec![p.clone()]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));

    // First click only arms the inline confirmation: nothing is sent yet.
    let first = state.disconnect_click(&records, &v);
    assert_eq!(first.level, NoticeLevel::Warning);
    assert!(first.text.contains("Подтвердите отключение"), "{}", first.text);
    assert!(records.calls().is_empty());
    assert_eq!(
        state.confirm_disconnect.as_ref().unwrap().login(),
        "alice@example.test"
    );

    // The second click is the confirmation and queues the command.
    let notice = state.disconnect_click(&records, &v);
    assert!(notice.text.contains("запрошено"), "{}", notice.text);
    assert!(!notice.text.contains("отключён"), "no success before the record");
    assert_eq!(records.calls(), vec!["disconnect(alice@example.test)"]);
    assert!(state.pending_disconnect.is_some());
    assert!(state.confirm_disconnect.is_none());

    // The same pre-command view cannot confirm anything.
    assert!(state.observe(&v).is_none());
    assert!(state.pending_disconnect.is_some());

    // Tombstone: the account is hidden but its final record failed.
    p.deleting = true;
    p.profile = None;
    v.profiles = vec![p.clone()];
    let notice = state.observe(&v).expect("failed deletion must be reported");
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(notice.text.contains("Удаление не завершено"), "{}", notice.text);
    assert!(state.pending_disconnect.is_none());
    assert!(state.selected_profile(&v).unwrap().deleting);

    // Retry deletion sends the explicit retry command for that same key.
    let notice = state.retry_disconnect(&records, &v);
    assert!(notice.text.contains("Повтор удаления"), "{}", notice.text);
    assert_eq!(records.calls().last().unwrap(), "retry_disconnect(alice@example.test)");
    assert!(state.pending_disconnect.is_some());

    // Only a view without the profile is the recorded removal.
    let v = view_of(Vec::new());
    let notice = state.observe(&v).expect("confirmation");
    assert_eq!(notice.level, NoticeLevel::Success);
    assert!(notice.text.contains("Аккаунт отключён"), "{}", notice.text);
    assert!(state.pending_disconnect.is_none());
    assert!(state.selected_account.is_none());
}

#[test]
fn a_pending_deletion_can_be_selected_and_retried_but_not_changed_otherwise() {
    let id = ids(&["alice@example.test"])[0];
    let mut p = profile(id, "alice@example.test");
    p.deleting = true;
    p.profile = None;
    let v = view_of(vec![p]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));

    let notice = state.set_paused(&records, &v, true);
    assert!(notice.text.contains("уже удаляется"), "{}", notice.text);
    assert!(records.calls().is_empty());

    let notice = state.request_disconnect(&records, &v);
    assert!(notice.text.contains("уже удаляется"), "{}", notice.text);
    assert!(records.calls().is_empty());

    let notice = state.retry_disconnect(&records, &v);
    assert!(notice.text.contains("Повтор удаления"));
    assert_eq!(records.calls(), vec!["retry_disconnect(alice@example.test)"]);

    // No pending deletion: retry is refused without a command.
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    let notice = state.retry_disconnect(&records, &v);
    assert!(notice.text.contains("нет незавершённого удаления"));
    assert!(records.calls().is_empty());
}

#[test]
fn a_rebuilt_view_keeps_selection_by_identity_not_by_index() {
    let all = ids(&["alice@example.test", "bob@example.test"]);
    let alice = profile(all[0], "alice@example.test");
    let bob = profile(all[1], "bob@example.test");
    let mut state = DialogState::default();
    let v = view_of(vec![alice.clone(), bob.clone()]);
    state.ensure_selection(&v);
    assert_eq!(state.selected_account.as_ref().unwrap().login(), "alice@example.test");
    state.selected_calendar = Some(url("alice/work/"));

    // A view with reordered accounts and the same collection keeps both.
    let v2 = view_of(vec![bob.clone(), alice.clone()]);
    state.observe(&v2);
    state.ensure_selection(&v2);
    assert_eq!(state.selected_account.as_ref().unwrap().login(), "alice@example.test");
    assert_eq!(state.selected_calendar.as_ref().unwrap(), &url("alice/work/"));

    // If the selected account vanished, selection clears (and falls back to first).
    let v3 = view_of(vec![bob.clone()]);
    state.observe(&v3);
    state.ensure_selection(&v3);
    assert_eq!(state.selected_account.as_ref().unwrap().login(), "bob@example.test");
    assert!(state.selected_calendar.is_none());

    // Selecting a calendar from another account is ignored by the model.
    state.selected_calendar = Some(url("alice/work/"));
    state.ensure_selection(&v3);
    assert!(state.selected_calendar.is_none());
}

#[test]
fn selecting_a_new_account_never_reuses_the_previous_calendar_or_interval_selection() {
    let all = ids(&["alice@example.test", "bob@example.test"]);
    let v = view_of(vec![
        profile(all[0], "alice@example.test"),
        profile(all[1], "bob@example.test"),
    ]);
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    state.selected_calendar = Some(url("alice/work/"));
    // A pointer to the same href in another account is impossible here:
    // the href path itself is account-specific and the model verifies it.
    let selected = state.selected_collection(&v).unwrap();
    assert_eq!(selected.href, url("alice/work/"));

    state.selected_account = Some(ProfileKey::yandex("bob@example.test"));
    assert!(state.selected_collection(&v).is_none());
}

#[test]
fn debug_output_and_notices_never_carry_the_password_or_the_login() {
    let id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::new();
    let mut state = DialogState::default();
    let attempt = state.attempt_login(&records, &v, "alice@example.test", "super-secret-app-password");
    assert!(matches!(attempt, LoginAttempt::Queued(_)));

    let debug = format!("{state:?}");
    assert!(!debug.contains("alice@example.test"), "{debug}");
    assert!(!debug.contains("super-secret-app-password"), "{debug}");
    assert!(!debug.contains("caldav"), "{debug}");
    assert!(debug.contains("<redacted>"), "{debug}");
    assert!(!format!("{:?}", state.notice()).contains("alice@example.test"));
    assert!(!format!("{:?}", attempt).contains("alice@example.test"));
    assert!(!format!("{:?}", attempt).contains("super-secret-app-password"));
}

#[test]
fn view_debug_stays_redacted_when_the_dialog_reads_it() {
    let id = ids(&["alice@example.test"])[0];
    let mut v = view_of(vec![profile(id, "alice@example.test")]);
    v.notice = Some(crate::calendar_sync::coordinator::ViewNotice {
        at: t0(),
        text: "Хранилище календарей: профиль не найден.".to_owned(),
    });
    let debug = format!("{v:?}");
    assert!(!debug.contains("alice@example.test"));
    assert!(!debug.contains("Основной"));
}

#[test]
fn no_accounts_is_an_explicit_empty_state_not_an_error() {
    let v = view_of(Vec::new());
    assert!(v.profiles.is_empty());
    let state = DialogState::default();
    assert!(state.selected_profile(&v).is_none());
    assert!(state.selected_collection(&v).is_none());
}

// ---- real coordinator, local vault fixture (no network) -------------------

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::calendar_sync::coordinator::CalendarCoordinator;
use crate::calendar_sync::CalendarVault;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "w-clock-calendar-dialog-{}-{label}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp dir");
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The dialog model against a real CalendarCoordinator over an encrypted
/// temporary vault: login (custom domain), pause, interval, re-login (no
/// duplicate, settings survive), confirmed disconnect (only that profile) and
/// a fresh login with defaults afterwards. No transport is ever called
/// because the coordinator has no verified zone yet.
#[test]
fn real_coordinator_round_trip_covers_login_pause_interval_relogin_and_disconnect() {
    let dir = TestDir::new("flow");
    let transport: Arc<dyn Transport> = Arc::new(NoTransport);
    let vault = CalendarVault::open(dir.path.join("calendar-vault.bin"), transport).unwrap();
    let coordinator = CalendarCoordinator::start(vault);
    let mut state = DialogState::default();

    let view = coordinator.view();
    assert!(view.profiles.is_empty());
    let attempt = state.attempt_login(
        &coordinator,
        &view,
        " User@Company.Example ",
        "fixture-application-password",
    );
    let key = match &attempt {
        LoginAttempt::Queued(key) => key.clone(),
        other => panic!("expected Queued, got {other:?}"),
    };
    assert_eq!(key.login(), "user@company.example");

    wait_until(
        || {
            let view = coordinator.view();
            view.profiles.len() == 1
                && view.profiles[0].key.login() == "user@company.example"
                && view.profiles[0].profile.is_some()
        },
        "the login profile in the coordinator view",
    );
    let view = coordinator.view();
    let id = view.profiles[0].profile.unwrap();
    assert_eq!(view.profiles[0].interval_minutes, 5);
    assert!(!view.profiles[0].paused);
    state.observe(&view);
    state.ensure_selection(&view);
    assert_eq!(state.selected_account.as_ref().unwrap(), &key);

    let notice = state.set_paused(&coordinator, &view, true);
    assert_eq!(notice.level, NoticeLevel::Info);
    wait_until(
        || coordinator.view().profile(id).map(|p| p.paused) == Some(true),
        "paused flag in the stored view",
    );

    let view = coordinator.view();
    let notice = state.set_interval(&coordinator, &view, "17");
    assert_eq!(notice.level, NoticeLevel::Info);
    wait_until(
        || coordinator.view().profile(id).map(|p| p.interval_minutes) == Some(17),
        "the new interval in the stored view",
    );

    // Re-login with the same address in another letter case: same key, same
    // ProfileId, one profile only, and the saved pause/interval survive.
    let view = coordinator.view();
    let before = view.version;
    let attempt = state.attempt_login(
        &coordinator,
        &view,
        "USER@company.example",
        "fixture-application-password",
    );
    assert!(matches!(attempt, LoginAttempt::Queued(_)));
    coordinator.tick().unwrap();
    wait_until(|| coordinator.view().version > before, "view after re-login tick");
    let view = coordinator.view();
    assert_eq!(view.profiles.len(), 1, "re-login must not add a duplicate");
    assert_eq!(view.profiles[0].profile, Some(id), "re-login keeps the ProfileId");
    assert!(view.profiles[0].paused);
    assert_eq!(view.profiles[0].interval_minutes, 17);

    let view = coordinator.view();
    let armed = state.disconnect_click(&coordinator, &view);
    assert!(armed.text.contains("Подтвердите отключение"), "{}", armed.text);
    assert_eq!(coordinator.view().profiles.len(), 1, "first click must not delete");
    let notice = state.disconnect_click(&coordinator, &view);
    assert!(notice.text.contains("запрошено"), "{}", notice.text);
    wait_until(|| coordinator.view().profiles.is_empty(), "confirmed disconnect view");
    let view = coordinator.view();
    let notice = state.observe(&view).expect("disconnect confirmation");
    assert_eq!(notice.level, NoticeLevel::Success);
    assert!(notice.text.contains("Аккаунт отключён"));
    assert!(state.pending_disconnect.is_none());

    // After a confirmed disconnect the same address starts from defaults.
    let view = coordinator.view();
    let attempt = state.attempt_login(
        &coordinator,
        &view,
        "user@company.example",
        "fixture-application-password",
    );
    assert!(matches!(attempt, LoginAttempt::Queued(_)));
    wait_until(
        || coordinator.view().profiles.len() == 1,
        "a fresh login after disconnect",
    );
    let view = coordinator.view();
    assert_eq!(view.profiles[0].interval_minutes, 5);
    assert!(!view.profiles[0].paused);

    coordinator.shutdown();
    coordinator.join_owner();
}

#[test]
fn disconnect_confirmation_is_disarmed_by_another_action_or_a_selection_change() {
    let all = ids(&["alice@example.test", "bob@example.test"]);
    let v = view_of(vec![
        profile(all[0], "alice@example.test"),
        profile(all[1], "bob@example.test"),
    ]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));

    state.disconnect_click(&records, &v);
    assert!(state.confirm_disconnect.is_some());
    // Any other action disarms the confirmation.
    state.set_paused(&records, &v, true);
    assert!(state.confirm_disconnect.is_none());
    assert!(records.calls().iter().all(|call| call.starts_with("paused(")));

    // A second arm is cancelled when the selected identity falls back.
    state.disconnect_click(&records, &v);
    assert!(state.confirm_disconnect.is_some());
    let v2 = view_of(vec![profile(all[1], "bob@example.test")]);
    state.observe(&v2);
    state.ensure_selection(&v2);
    assert_eq!(state.selected_account.as_ref().unwrap().login(), "bob@example.test");
    assert!(state.confirm_disconnect.is_none());

    // A view that marks the account as a pending deletion disarms it too.
    let mut deleting = profile(all[0], "alice@example.test");
    deleting.deleting = true;
    deleting.profile = None;
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    state.disconnect_click(&records, &v);
    assert!(state.confirm_disconnect.is_some());
    let v3 = view_of(vec![deleting]);
    state.observe(&v3);
    assert!(state.confirm_disconnect.is_none());
}

#[test]
fn the_first_disconnect_click_never_sends_a_command_and_hides_no_success() {
    let id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    let notice = state.disconnect_click(&records, &v);
    assert!(notice.text.contains("нажмите «Подтвердить отключение» ещё раз"), "{}", notice.text);
    assert!(records.calls().is_empty());
    assert!(state.notice().as_ref().unwrap().text.contains("Подтвердите"));
    assert!(state.pending_disconnect.is_none());
    assert!(account_row(&v.profiles[0], v.sampled_at).contains("интервал 5 мин"));
}

// ---- review regressions: startup polling, layout, list identity/scroll -----

#[test]
fn startup_error_is_displayed_without_a_coordinator_and_settles_the_poll() {
    let mut source = DialogSource::default();
    assert_eq!(startup_message(&source).unwrap(), "Календари запускаются…");
    assert!(!startup_is_settled(&source));

    source.startup_error = Some("не удалось открыть хранилище календарей: тест".to_owned());
    let text = startup_message(&source).expect("startup error text");
    assert!(text.contains("Календари недоступны"), "{text}");
    assert!(text.contains("не удалось открыть хранилище"), "{text}");
    assert!(startup_is_settled(&source), "the poll must stop after the stored error is shown");
}

#[test]
fn layout_frames_never_overlap_and_small_heights_scroll_the_whole_appearance_block() {
    for page in [CalendarPage::Yandex, CalendarPage::Google] {
    for dpi in [96u32, 120, 144, 192] {
        for outer_dip in [660i32, 700, 800, DIALOG_HEIGHT_DIP] {
            // A title bar + frame is at least ~39 DIP at 96 DPI. Subtract a
            // conservative 48 DIP so the numbers describe the CLIENT area of
            // the real window, not the outer window rectangle.
            let client_h = scale_dip(outer_dip - 48, dpi);
            let s = |d: i32| scale_dip(d, dpi);
            let heights = layout_list_heights(page, client_h, dpi);
            assert!(heights.accounts >= s(44), "{page:?}/{dpi}/{outer_dip}: {heights:?}");
            assert!(heights.info >= s(44), "{dpi}/{outer_dip}: {heights:?}");
            assert!(heights.calendars >= s(44), "{dpi}/{outer_dip}: {heights:?}");
            let virtual_h = dialog_content_height(client_h, dpi);
            assert_eq!(virtual_h, client_h.max(s(DIALOG_MIN_CONTENT_HEIGHT_DIP)));
            if outer_dip == DIALOG_HEIGHT_DIP {
                assert_eq!(virtual_h, client_h, "the default window needs no scrolling");
            } else {
                // 660/700-DIP windows now show the dialog's own scrollbar: no
                // control is squeezed, hidden or overlapped at small heights.
                assert!(virtual_h > client_h, "{dpi}/{outer_dip}: must scroll, not squeeze");
            }

            let gap = s(6);
            let button_h = s(28);
            let label_h = s(20);
            let accounts_top = layout_accounts_top(page, dpi);
            let (_after_accounts_label, bottom) = layout_fixed_height(dpi);
            let calendars_top = accounts_top
                + heights.accounts + gap
                + heights.info + gap
                + 2 * (button_h + gap)
                + label_h;
            let calendars_bottom = calendars_top + heights.calendars;
            // The appearance block moved to «Расписания…»: the list ends
            // directly above the subscription row, with no empty hole.
            assert_eq!(calendars_bottom, virtual_h - bottom);
            // Below the list: subscription + cancel row, the hint, zone, notice.
            let hint_h = s(CALENDAR_HINT_DIP);
            assert_eq!(
                bottom,
                gap + button_h + gap + hint_h + gap + s(20) + gap + s(46) + s(12),
                "the whole lower block is exactly the budget layout_dialog uses"
            );
            // The Google page has the explicit Desktop JSON setup: its hint
            // and button exactly occupy the former reserved area.
            assert_eq!(
                page_form_height(CalendarPage::Google, dpi),
                button_h + gap + s(GOOGLE_SETUP_HINT_DIP) + gap + button_h + gap
            );
            assert!(
                page_form_height(CalendarPage::Yandex, dpi)
                    != page_form_height(CalendarPage::Google, dpi)
            );
        }
    }
    }
}

#[test]
fn a_small_work_area_scrolls_the_same_virtual_content_instead_of_overlapping() {
    let dpi = 96;
    let client_h = 420; // e.g. 1366x768 at 125-150% leaves roughly this client height
    let virtual_h = dialog_content_height(client_h, dpi);
    assert!(virtual_h > client_h, "the dialog must become scrollable");
    assert_eq!(virtual_h, scale_dip(DIALOG_MIN_CONTENT_HEIGHT_DIP, dpi));
    for page in [CalendarPage::Yandex, CalendarPage::Google] {
        let heights = layout_list_heights(page, client_h, dpi);
        assert!(heights.accounts >= scale_dip(44, dpi), "{page:?}");
        assert!(heights.info >= scale_dip(44, dpi), "{page:?}");
        assert!(heights.calendars >= scale_dip(44, dpi), "{page:?}");
    }
    assert!(virtual_h - client_h > 0, "there is a scrollable bottom range");
}

#[test]
fn list_needs_rebuild_only_when_rows_or_identities_change() {
    let rows = vec!["a".to_owned(), "b".to_owned()];
    let ids = vec![7u32, 8];
    assert!(!list_needs_rebuild(&rows, &ids, &rows.clone(), &ids.clone()));
    let changed_rows = vec!["a".to_owned(), "B".to_owned()];
    assert!(list_needs_rebuild(&rows, &ids, &changed_rows, &ids));
    let changed_ids = vec![8u32, 7];
    assert!(list_needs_rebuild(&rows, &ids, &rows.clone(), &changed_ids));
}

#[test]
fn a_failed_lb_addstring_never_aligns_an_index_with_the_wrong_identity() {
    let ids = [ProfileKey::yandex("alice@example.test"), ProfileKey::yandex("bob@example.test"), ProfileKey::yandex("carol@example.test")];
    let rows: Vec<String> = ids.iter().map(|key| key.login().to_owned()).collect();
    let mut calls = 0usize;
    let aligned = add_rows_aligned(&ids, &rows, |_| {
        let index = calls;
        calls += 1;
        if index == 1 {
            -1
        } else {
            index as isize
        }
    });
    assert_eq!(aligned.len(), 1);
    for (index, key) in aligned.iter().enumerate() {
        assert_eq!(key.login(), ids[index].login(), "index {index} must match its key");
    }
    assert_eq!(calls, 2, "the loop stops at the first failed add");

    // A non-sequential index is a failure too: never map it wrongly.
    let aligned = add_rows_aligned(&ids, &rows, |_| 7);
    assert!(aligned.is_empty());
}

#[test]
fn startup_timer_decision_is_taken_from_the_snapshot_that_was_displayed() {
    // Snapshot shown by refresh_view: startup unresolved -> timer must stay.
    let mut source = DialogSource::default();
    let shown = startup_snapshot(&source);
    assert_eq!(shown.message.as_deref(), Some("Календари запускаются…"));
    assert!(!shown.settled);
    assert!(shown.keeps_timer());

    // Race: the worker stores the failure after this snapshot was taken (and
    // does not notify). A second read would say "settled" and disarm the
    // timer; the snapshot actually displayed still says keep polling.
    source.startup_error = Some("не удалось открыть хранилище календарей: тест".to_owned());
    assert!(shown.keeps_timer(), "the displayed snapshot keeps the timer armed");
    assert!(!shown.settled);

    // The next timer tick takes a new snapshot, shows the error, then stops.
    let next = startup_snapshot(&source);
    assert!(next.settled);
    assert!(!next.keeps_timer());
    assert!(next.message.unwrap().contains("не удалось открыть хранилище"));
}

// ---- T-009 appearance / preview / atomic save -------------------------------


#[test]
fn a_reused_login_with_a_fresh_profile_id_never_inherits_an_old_draft_row() {
    let old_id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(old_id, "alice@example.test")]);
    let mut state = DialogState::default();
    state.observe(&v);
    state.ensure_selection(&v);
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    state.selected_calendar = Some(url("alice/main/"));
    state.set_draft_visibility(&v, false);
    state.set_draft_color(&v, [1, 2, 3]);
    state.set_draft_thickness(&v, 8);
    let old_draft = state.appearance_draft.clone().unwrap();

    let new_id = relogin_profile_id("alice@example.test");
    let mut relogged = v.clone();
    relogged.profiles[0].profile = Some(new_id);

    // Even with publications skipped, the old transient row must not match the
    // new ProfileId through either preview overlay or the atomic update builder.
    let preview = relogged.with_appearance_draft(&old_draft);
    assert!(preview.profiles[0].collections[0].visible);
    assert_eq!(
        preview.style_for(&preview.profiles[0], &preview.profiles[0].collections[0]),
        crate::calendar_sync::appearance::CalendarStyle::default()
    );
    assert!(old_draft.build_update(&relogged).collections.is_empty());

    // The next observation drops the old row and ends the active preview so
    // its ShellState copy is cleared by the normal previewing transition.
    state.appearance_previewing = true;
    let notice = state.observe(&relogged).expect("preview ended notice");
    assert!(notice.text.contains("Предпросмотр снят"), "{}", notice.text);
    assert!(!state.appearance_previewing);
    let row = state.selected_draft_row(&relogged).unwrap();
    assert_eq!(row.profile, Some(new_id));
    assert!(row.visible);
    assert_eq!(
        row.style,
        crate::calendar_sync::appearance::CalendarStyle::default()
    );
}


#[test]
fn a_vanished_collection_ends_preview_and_drops_its_draft_row() {
    let id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let mut state = DialogState::default();
    state.observe(&v);
    state.appearance_previewing = true;
    let empty = view_of(Vec::new());
    let notice = state.observe(&empty).expect("preview ended notice");
    assert!(notice.text.contains("Предпросмотр снят"), "{}", notice.text);
    assert!(!state.appearance_previewing);
    assert!(state.appearance_draft.as_ref().unwrap().collections.is_empty());
}

#[test]
fn a_stale_dialog_generation_can_never_be_mistaken_for_a_live_dialog() {
    let first = next_dialog_generation();
    let second = next_dialog_generation();
    assert!(first > 0 && second > first, "generations are unique and monotonic");
    // With no open dialog in this test thread, even a non-null handle cannot
    // pass the generation/instance check (the colour chooser uses this before
    // touching any pointer after its nested loop).
    assert!(!unsafe { dialog_is_current(std::ptr::null_mut(), first) });
    assert!(!unsafe { dialog_is_current(0x1234usize as HWND, second) });
}


#[test]
fn shared_gap_and_weekdays_are_editable_without_any_account() {
    let v = view_of(Vec::new());
    let mut state = DialogState::default();
    state.observe(&v);
    assert!(state.appearance_draft.is_some());
    let notice = state.set_draft_gap(&v, 8);
    assert_eq!(notice.level, NoticeLevel::Info);
    let notice = state.set_draft_weekdays(&v, WeekdaysPlacement::Outside);
    assert_eq!(notice.level, NoticeLevel::Info);
    assert_eq!(
        state.appearance_draft.as_ref().unwrap().appearance,
        crate::calendar_sync::appearance::CalendarAppearance {
            gap: 8,
            weekdays: WeekdaysPlacement::Outside
        }
    );
    // The saved view has not changed and nothing was sent to the coordinator.
    assert_eq!(v.appearance, crate::calendar_sync::appearance::CalendarAppearance::default());
    assert!(state.appearance_draft_differs(&v));

    let records = Records::new();
    state.save_appearance(&records, &v);
    let updates = records.appearance_updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].appearance.gap, 8);
    assert_eq!(updates[0].appearance.weekdays, WeekdaysPlacement::Outside);
    assert!(updates[0].collections.is_empty());
    assert!(records.calls().iter().any(|call| call.starts_with("appearance(")));

    // Values are validated, never clamped to the accepted range.
    let bad = state.set_draft_gap(&v, 9);
    assert_eq!(bad.level, NoticeLevel::Warning);
    assert_eq!(state.appearance_draft.as_ref().unwrap().appearance.gap, 8);
}

#[test]
fn visibility_colour_and_thickness_are_draft_only_until_the_atomic_save_is_confirmed() {
    let id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&v);
    state.ensure_selection(&v);
    let href = url("alice/main/");
    state.selected_account = Some(ProfileKey::yandex("alice@example.test"));
    state.selected_calendar = Some(href.clone());

    state.set_draft_visibility(&v, false);
    state.set_draft_color(&v, [1, 2, 3]);
    state.set_draft_thickness(&v, 8);
    // No command was sent by, or instead of, a visibility edit: subscription
    // is a different control and a different (unchanged) saved value.
    assert!(records.calls().is_empty());
    assert!(v.profiles[0].collections[0].visible);
    assert!(v.profiles[0].collections[0].selected);
    let row = state.selected_draft_row(&v).unwrap();
    assert!(!row.visible);
    assert_eq!(row.style.color, [1, 2, 3]);
    assert_eq!(row.style.thickness, 8);

    let notice = state.save_appearance(&records, &v);
    assert_eq!(notice.level, NoticeLevel::Info);
    assert!(notice.text.contains("запрошено"), "{}", notice.text);
    let updates = records.appearance_updates();
    assert_eq!(updates.len(), 1);
    let update = &updates[0];
    assert_eq!(update.collections.len(), 1);
    let change = &update.collections[0];
    assert_eq!(change.profile, id);
    assert_eq!(change.principal, v.profiles[0].principal);
    assert_eq!(change.href, href);
    assert!(!change.visible);
    assert_eq!(change.style.color, [1, 2, 3]);
    assert_eq!(change.style.thickness, 8);
    assert!(state.appearance_pending.is_some());
    assert!(state.notice().as_ref().unwrap().text.contains("запрошено"));
    let request = update.request;
    assert_ne!(request, 0, "the command must carry a fresh unique receipt id");
    assert_eq!(state.appearance_pending.as_ref().unwrap().request, request);
    assert_eq!(records.appearance_updates()[0].request, request);

    // A foreign view notice (or matching saved data without a receipt) is not
    // evidence of this command's outcome and must keep it pending.
    let mut decoy = v.clone();
    decoy.notice = Some(crate::calendar_sync::coordinator::ViewNotice {
        at: t0() + Duration::from_secs(1),
        text: "Посторонний сбой.".to_owned(),
    });
    assert!(state.observe(&decoy).is_none());
    assert!(state.appearance_pending.is_some());
    let mut wrong_receipt = after_data(&v, id, &href);
    wrong_receipt.appearance_receipt = Some(crate::calendar_sync::appearance::AppearanceReceipt {
        request: request + 100,
        outcome: Ok(()),
    });
    assert!(state.observe(&wrong_receipt).is_none());
    assert!(state.appearance_pending.is_some());

    // Only the receipt of this exact request confirms the save; the view data
    // is written by the same coordinator publication.
    let mut after = after_data(&v, id, &href);
    after.appearance_receipt = Some(crate::calendar_sync::appearance::AppearanceReceipt {
        request,
        outcome: Ok(()),
    });
    state.appearance_previewing = true;
    let confirmed = state.observe(&after).expect("confirmation notice");
    assert_eq!(confirmed.level, NoticeLevel::Success);
    assert!(confirmed.text.contains("Оформление сохранено"));
    assert!(state.appearance_pending.is_none());
    assert!(!state.appearance_previewing);
    assert_eq!(state.selected_draft_row(&after).unwrap().style.thickness, 8);
    assert!(!state.selected_draft_row(&after).unwrap().visible);
}

fn after_data(
    before: &CalendarView,
    _id: ProfileId,
    href: &Url,
) -> CalendarView {
    let mut after = before.clone();
    after.profiles[0].collections[0].visible = false;
    let principal = after.profiles[0].principal.clone().unwrap();
    let account = after.profiles[0].key.clone();
    let key = crate::calendar_sync::identity::YandexCollectionKey::new(
        account,
        principal,
        href.clone(),
    )
    .unwrap();
    after
        .styles
        .push(crate::calendar_sync::appearance::CalendarStyleView {
            key: crate::calendar_sync::identity::CalendarCollectionKey::Yandex(key),
            style: crate::calendar_sync::appearance::CalendarStyle::new([1, 2, 3], 8),
        });
    after
}

#[test]
fn a_refused_appearance_receipt_is_explained_and_keeps_the_draft() {
    let id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&v);
    state.set_draft_gap(&v, 4);
    state.save_appearance(&records, &v);
    assert!(state.appearance_pending.is_some());
    let request = state.appearance_pending.as_ref().unwrap().request;
    assert!(records.appearance_updates().len() == 1);

    let mut refused = v.clone();
    // The clock is deliberately frozen and the text is identical to a later
    // refusal too: only the request id on the receipt decides.
    refused.appearance_receipt = Some(crate::calendar_sync::appearance::AppearanceReceipt {
        request,
        outcome: Err("Календарь для оформления не найден или сменил владельца.".to_owned()),
    });
    let notice = state.observe(&refused).expect("refusal notice");
    assert_eq!(notice.level, NoticeLevel::Error);
    assert!(notice.text.contains("Оформление не сохранено"), "{}", notice.text);
    assert!(notice.text.contains("сменил владельца"), "{}", notice.text);
    assert!(state.appearance_pending.is_none());
    // The user's draft survives a refusal so it can be corrected or cancelled.
    assert_eq!(state.appearance_draft.as_ref().unwrap().appearance.gap, 4);
}

#[test]
fn a_foreign_notice_or_an_identical_failure_at_frozen_time_is_keyed_by_request() {
    let v = view_of(Vec::new());
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&v);
    state.set_draft_gap(&v, 4);
    state.save_appearance(&records, &v);
    let request = state.appearance_pending.as_ref().unwrap().request;

    // The same clock (sampled_at) and identical notice text are irrelevant:
    // without this request's receipt there is no outcome, so pending remains.
    let mut foreign = v.clone();
    foreign.notice = Some(crate::calendar_sync::coordinator::ViewNotice {
        at: v.sampled_at,
        text: "Календарь для оформления не найден или сменил владельца.".to_owned(),
    });
    assert!(state.observe(&foreign).is_none());
    assert!(state.appearance_pending.is_some());

    // A different request id carrying the identical error text is not ours.
    let mut other = v.clone();
    other.appearance_receipt = Some(crate::calendar_sync::appearance::AppearanceReceipt {
        request: request + 1,
        outcome: Err("Календарь для оформления не найден или сменил владельца.".to_owned()),
    });
    assert!(state.observe(&other).is_none());
    assert!(state.appearance_pending.is_some());

    // Our request's receipt settles it even with frozen time and the same
    // failure text as before: the request id is the only receipt key.
    let mut ours = v.clone();
    ours.appearance_receipt = Some(crate::calendar_sync::appearance::AppearanceReceipt {
        request,
        outcome: Err("Календарь для оформления не найден или сменил владельца.".to_owned()),
    });
    let notice = state.observe(&ours).expect("our refusal");
    assert!(notice.text.contains("Оформление не сохранено"));
    assert!(state.appearance_pending.is_none());
}

#[test]
fn a_success_receipt_confirms_even_if_the_collection_vanished_before_the_coalesced_view() {
    let id = ids(&["alice@example.test"])[0];
    let v = view_of(vec![profile(id, "alice@example.test")]);
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&v);
    state.set_draft_gap(&v, 4);
    state.save_appearance(&records, &v);
    let request = state.appearance_pending.as_ref().unwrap().request;

    let mut later = v.clone();
    later.version = v.version + 1;
    later.appearance.gap = 4; // the successful write is reflected in the view
    later.profiles.clear(); // collection disappeared after the write
    later.appearance_receipt = Some(crate::calendar_sync::appearance::AppearanceReceipt {
        request,
        outcome: Ok(()),
    });
    state.appearance_previewing = true;
    let notice = state.observe(&later).expect("receipt success");
    assert_eq!(notice.level, NoticeLevel::Success);
    assert!(state.appearance_pending.is_none(), "UI must unlock after success");
    assert!(!state.appearance_previewing, "saved view replaces the preview");
    // The draft is reset only now, after the successful receipt, and mirrors
    // the fresh view (the vanished collection cannot be resurrected).
    assert_eq!(state.appearance_draft.as_ref().unwrap().collections.len(), 0);
    assert_eq!(state.appearance_draft.as_ref().unwrap().appearance.gap, 4);
}


#[test]
fn each_appearance_command_gets_a_fresh_request_id() {
    let v = view_of(Vec::new());
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&v);
    state.set_draft_gap(&v, 3);
    state.save_appearance(&records, &v);
    let first = state.appearance_pending.as_ref().unwrap().request;

    let mut accepted = v.clone();
    accepted.appearance.gap = 3;
    accepted.appearance_receipt = Some(crate::calendar_sync::appearance::AppearanceReceipt {
        request: first,
        outcome: Ok(()),
    });
    assert!(state.observe(&accepted).is_some());
    state.set_draft_gap(&accepted, 4);
    state.save_appearance(&records, &accepted);
    let second = state.appearance_pending.as_ref().unwrap().request;
    assert!(second > first, "every command must carry its own request id");
    assert_eq!(records.appearance_updates().len(), 2);
    assert_eq!(records.appearance_updates()[1].request, second);
}

#[test]
fn a_full_command_queue_refuses_appearance_without_claiming_a_save() {
    let v = view_of(Vec::new());
    let records = Records::rejecting(CommandRejected::Full);
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.observe(&v);
    state.set_draft_gap(&v, 3);
    let notice = state.save_appearance(&records, &v);
    assert_eq!(notice.level, NoticeLevel::Error);
    assert!(!notice.text.contains("сохранено"), "{}", notice.text);
    assert!(state.appearance_pending.is_none());
    assert_eq!(state.appearance_draft.as_ref().unwrap().appearance.gap, 3);
}

// ---- T-007 Google dialog model: deterministic, window-free ----------------

fn glogin_view(
    attempt: u64,
    in_progress: bool,
    outcome: Option<Result<GoogleAccountKey, GoogleLoginError>>,
) -> GoogleLoginView {
    GoogleLoginView {
        attempt,
        in_progress,
        account: None,
        outcome,
    }
}

#[test]
fn google_accounts_are_distinguishable_without_raw_sub_or_control_characters() {
    let a = gaccount("opaque-sub-one", 1);
    let b = gaccount("opaque-sub-two", 2);
    let mut v = google_view_of(vec![a.clone(), b.clone()]);
    v.google_accounts[0].calendars[0].display_name =
        Some("\u{0007}Основной\nкалендарь\u{0000}".to_owned());
    let row1 = google_account_row(&v.google_accounts[0], 0, v.sampled_at);
    let row2 = google_account_row(&v.google_accounts[1], 1, v.sampled_at);
    assert!(
        row1.starts_with("Google-аккаунт №1 «Основной календарь» — "),
        "{row1}"
    );
    assert!(row2.starts_with("Google-аккаунт №2 «Основной» — "), "{row2}");
    assert_ne!(row1, row2);
    for text in [&row1, &row2] {
        assert!(!text.contains("opaque-sub-one"));
        assert!(!text.contains("opaque-sub-two"));
        assert!(!text.contains('\n'));
        assert!(!text.contains('\u{0007}'));
    }
    let calendar_row = google_collection_row(&v.google_accounts[0].calendars[0], v.sampled_at);
    assert!(calendar_row.contains("Основной календарь"), "{calendar_row}");
    assert!(!calendar_row.chars().any(|c| c.is_control()), "{calendar_row:?}");
    assert_eq!(
        google_account_label(&v, &a.account),
        "Google-аккаунт №1 «Основной календарь»"
    );
    assert_eq!(google_account_label(&v, &gkey("not-in-view")), "Google-аккаунт");
    // No primary calendar name or an empty one stays a plain numbered label.
    let mut unnamed = gaccount("opaque-sub-three", 3);
    unnamed.calendars[0].display_name = Some("  \u{0007}\n ".to_owned());
    assert_eq!(google_account_numbered_label(0, &unnamed), "Google-аккаунт №1");
    unnamed.calendars[0].primary = false;
    unnamed.calendars[1].display_name = Some("Дополнительный".to_owned());
    assert_eq!(google_account_numbered_label(0, &unnamed), "Google-аккаунт №1");
    assert!(!row1.contains("primary-id"));
    assert!(!row1.contains("opaque-sub"));
    let details = google_account_details(&v.google_accounts[0], 0, v.sampled_at);
    assert!(!details.contains("opaque-sub"));
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google.selected_account = Some(a.account.clone());
    state.observe(&v);
    let printed = format!("{state:?}");
    assert!(!printed.contains("opaque-sub"), "{printed}");
    assert!(!printed.contains("токен"), "{printed}");
}

#[test]
fn google_login_succeeds_only_after_its_own_attempt_receipt() {
    let key = gkey("google-sub-A");
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;

    let started = state.google_login_start(&records, 7);
    assert_eq!(started.level, NoticeLevel::Info);
    assert!(!started.text.contains("сохранён"));
    assert_eq!(state.google.login_attempt(), Some(1));
    assert_eq!(state.google.login_attempt_generation(), Some(7));
    assert_eq!(records.calls(), vec!["google_login_start(1)"]);

    let progress = glogin_view(1, true, None);
    records.google_view.replace(progress.clone());
    assert_eq!(records.google_login_view(), progress);
    assert!(state.observe_google_login(7, &progress).is_none());
    assert!(state.google.login_attempt().is_some());

    let done = glogin_view(1, false, Some(Ok(key.clone())));
    let notice = state
        .observe_google_login(7, &done)
        .expect("own success receipt");
    assert_eq!(notice.level, NoticeLevel::Success);
    assert!(notice.text.contains("доступ сохранён"));
    assert_eq!(state.google.selected_account.as_ref(), Some(&key));
    assert!(state.selected_account.is_none());
    assert_eq!(state.google.login_attempt(), None);
    assert!(state.observe_google_login(7, &done).is_none(), "consumed once");
}

#[test]
fn google_login_start_errors_are_safe_and_claim_nothing() {
    for (error, needle) in [
        (GoogleLoginStartError::Busy, "уже выполняется"),
        (GoogleLoginStartError::StaleSession, "устарел"),
        (GoogleLoginStartError::Full, "переполнена"),
        (GoogleLoginStartError::Stopped, "остановлены"),
    ] {
        let records = Records {
            google_start_error: Some(error),
            ..Records::default()
        };
        let mut state = DialogState::default();
        state.page = CalendarPage::Google;
        let notice = state.google_login_start(&records, 1);
        assert_eq!(notice.level, NoticeLevel::Error, "{error:?}");
        assert!(notice.text.contains(needle), "{notice:?}");
        assert!(state.google.login_attempt().is_none());
        assert!(records.calls().is_empty());
    }
}

#[test]
fn google_login_repeat_while_in_progress_keeps_the_original_attempt() {
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google_login_start(&records, 1);
    assert_eq!(state.google.login_attempt(), Some(1));
    let busy = Records {
        google_start_error: Some(GoogleLoginStartError::Busy),
        ..Records::default()
    };
    let notice = state.google_login_start(&busy, 1);
    assert!(notice.text.contains("уже выполняется"), "{}", notice.text);
    assert_eq!(state.google.login_attempt(), Some(1));
    assert_eq!(state.google.login_attempt_generation(), Some(1));
    assert!(busy.calls().is_empty());
}

#[test]
fn google_login_cancel_is_synchronous_only_for_this_window_generation() {
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google_login_start(&records, 7);
    let called = records.google_cancel_called.borrow()[0].clone();

    // Another window generation cannot cancel or observe this attempt.
    let wrong = state.google_cancel_login_click(8);
    assert!(wrong.text.contains("другим окном"), "{}", wrong.text);
    assert!(!called.get());
    assert!(state.observe_google_login(8, &glogin_view(1, true, None)).is_none());
    assert_eq!(state.google.login_attempt(), Some(1));
    assert!(!state.google_login_closed(8));
    assert!(!called.get());
    assert_eq!(state.google.login_attempt(), Some(1));

    let cancel = state.google_cancel_login_click(7);
    assert_eq!(cancel.level, NoticeLevel::Info);
    assert!(cancel.text.contains("отменён"), "{}", cancel.text);
    assert!(called.get());
    assert_eq!(state.google.login_attempt(), None);
    let repeated = state.google_cancel_login_click(7);
    assert!(repeated.text.contains("не запускался"), "{}", repeated.text);
}

#[test]
fn google_cancel_after_commit_is_not_confirmed_and_the_write_outcome_wins() {
    let records = Records::new();
    records.google_cancel_accept.set(Some(false));
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google_login_start(&records, 3);

    let notice = state.google_cancel_login_click(3);
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(notice.text.contains("отмена не принята"), "{}", notice.text);
    assert!(!notice.text.contains("отменён"), "{}", notice.text);
    assert!(state.google.login_attempt().is_some());

    let key = gkey("google-sub-A");
    let done = state
        .observe_google_login(3, &glogin_view(1, false, Some(Ok(key.clone()))))
        .expect("the committed write outcome");
    assert_eq!(done.level, NoticeLevel::Success);
    assert_eq!(state.google.selected_account.as_ref(), Some(&key));
    assert_eq!(state.google.login_attempt(), None);
}

#[test]
fn a_foreign_attempt_receipt_is_never_our_success() {
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google_login_start(&records, 4);

    let foreign = glogin_view(2, false, Some(Ok(gkey("google-sub-A"))));
    let notice = state
        .observe_google_login(4, &foreign)
        .expect("lost attempt notice");
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(notice.text.contains("больше не активен"), "{}", notice.text);
    assert!(state.google.selected_account.is_none());
    assert_eq!(state.google.login_attempt(), None);
    // The old attempt's late success is ignored after that loss.
    assert!(state
        .observe_google_login(4, &glogin_view(1, false, Some(Ok(gkey("google-sub-A")))))
        .is_none());
}

#[test]
fn closing_the_dialog_during_login_cancels_its_attempt_and_silences_late_receipts() {
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google_login_start(&records, 11);
    let before = state.notice().cloned();
    assert!(state.google_login_closed(11));
    assert!(records.google_cancel_called.borrow()[0].get());
    assert_eq!(state.google.login_attempt(), None);
    let late = state.observe_google_login(
        11,
        &glogin_view(1, false, Some(Ok(gkey("google-sub-A")))),
    );
    assert!(late.is_none());
    assert_eq!(
        state.notice().as_ref().map(|n| n.text.clone()),
        before.as_ref().map(|n| n.text.clone())
    );
    assert!(state.google.selected_account.is_none());

    // Closing while the write is already committing cannot cancel it either;
    // the closed window still receives no late notice.
    let committing = Records::new();
    committing.google_cancel_accept.set(Some(false));
    let mut second = DialogState::default();
    second.page = CalendarPage::Google;
    second.google_login_start(&committing, 12);
    assert!(!second.google_login_closed(12));
    assert_eq!(second.google.login_attempt(), None);
    let prior = second.notice().cloned();
    assert!(second
        .observe_google_login(12, &glogin_view(1, false, Some(Ok(gkey("x")))))
        .is_none());
    assert_eq!(
        second.notice().as_ref().map(|n| n.text.clone()),
        prior.as_ref().map(|n| n.text.clone())
    );
}

#[test]
fn google_login_progress_and_timer_follow_only_own_active_watch() {
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    let generation = 9;
    let own_progress = glogin_view(1, true, None);
    assert!(!state.google_login_watch_active_for(generation));
    assert!(state.google_login_progress_text(generation, &own_progress).is_none());
    assert!(google_login_progress_text(&own_progress, None).is_none());

    state.google_login_start(&records, generation);
    assert!(state.google_login_watch_active_for(generation));
    assert!(!state.google_login_watch_active_for(generation + 1));
    assert_eq!(
        state.google_login_progress_text(generation, &own_progress).as_deref(),
        Some("Вход Google: ожидается подтверждение…")
    );
    assert!(state.google_login_progress_text(generation + 1, &own_progress).is_none());
    let own_done = glogin_view(1, false, Some(Ok(gkey("google-sub-A"))));
    assert!(
        state.google_login_progress_text(generation, &own_done).is_none(),
        "a terminal outcome is never rendered as progress text"
    );
    let foreign = glogin_view(77, true, None);
    assert!(state.google_login_progress_text(generation, &foreign).is_none());
    assert!(google_login_progress_text(&foreign, Some(1)).is_none());

    let _ = state.observe_google_login(generation, &own_done);
    assert!(!state.google_login_watch_active_for(generation));
    assert!(state.google_login_progress_text(generation, &own_progress).is_none());
}

#[test]
fn a_reopened_window_does_not_show_the_global_login_progress_or_outcome() {
    let records = Records::new();
    let mut first = DialogState::default();
    first.page = CalendarPage::Google;
    first.google_login_start(&records, 1);
    let progress = glogin_view(1, true, None);
    assert!(first.google_login_progress_text(1, &progress).is_some());
    assert!(first.google_login_closed(1));

    // google_login_view still holds the old attempt; the reopened window has
    // a new generation and no watch, so neither progress nor a notice appears.
    let mut reopened = DialogState::default();
    reopened.page = CalendarPage::Google;
    assert!(reopened.observe_google_login(2, &progress).is_none());
    assert!(!reopened.google_login_watch_active_for(2));
    assert!(reopened.google_login_progress_text(2, &progress).is_none());
    assert!(reopened.notice().is_none());

    let cancelled = glogin_view(1, false, Some(Err(GoogleLoginError::Cancelled)));
    assert!(reopened.observe_google_login(2, &cancelled).is_none());
    assert!(reopened.notice().is_none());
    assert!(reopened.google_login_progress_text(2, &cancelled).is_none());

    // The same applies to an earlier window's terminal success.
    let old_success = glogin_view(1, false, Some(Ok(gkey("google-sub-A"))));
    let mut reopened_after_success = DialogState::default();
    reopened_after_success.page = CalendarPage::Google;
    assert!(reopened_after_success.observe_google_login(3, &old_success).is_none());
    assert!(reopened_after_success.notice().is_none());
    assert!(reopened_after_success.google.selected_account.is_none());
    assert!(reopened_after_success.google_login_progress_text(3, &old_success).is_none());
}

#[test]
fn google_disconnect_is_refused_while_own_login_watch_is_active_and_returns_after_it() {
    let view = google_view_one();
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.observe(&view);
    state.ensure_selection(&view);
    state.google_login_start(&records, 4);
    assert!(state.google_login_watch_active_for(4));

    // While THIS dialog owns an active sign-in, disconnect is refused before
    // arming: no command is queued and the watch is kept for close-time cancel.
    let refused = state.disconnect_click(&records, &view);
    assert_eq!(refused.level, NoticeLevel::Warning);
    assert!(refused.text.contains("Сначала завершите вход"), "{}", refused.text);
    assert!(refused.text.contains("Отменить вход"), "{}", refused.text);
    assert!(state.google.confirm_disconnect.is_none());
    assert!(state.google_login_watch_active_for(4));
    assert_eq!(state.google.login_attempt(), Some(1));
    assert_eq!(records.calls(), vec!["google_login_start(1)"], "no disconnect was queued");

    // The second click cannot confirm either; the active attempt is intact.
    let again = state.disconnect_click(&records, &view);
    assert_eq!(again.level, NoticeLevel::Warning);
    assert!(state.google.confirm_disconnect.is_none());
    assert_eq!(records.calls(), vec!["google_login_start(1)"]);

    // Closing still cancels the own active attempt through its handle.
    assert!(state.google_login_closed(4));
    assert!(records.google_cancel_called.borrow()[0].get());
    assert!(!state.google_login_watch_active_for(4));

    // After the login completes, the same dialog may disconnect the account.
    let records = Records::new();
    let mut completed = DialogState::default();
    completed.page = CalendarPage::Google;
    completed.observe(&view);
    completed.ensure_selection(&view);
    completed.google_login_start(&records, 5);
    let done = completed
        .observe_google_login(5, &glogin_view(1, false, Some(Ok(gkey("google-sub-A")))))
        .expect("own login completion");
    assert_eq!(done.level, NoticeLevel::Success);
    assert!(!completed.google_login_watch_active_for(5));
    let armed = completed.disconnect_click(&records, &view);
    assert!(armed.text.contains("Подтвердите отключение"), "{}", armed.text);
    assert_eq!(
        records.calls(),
        vec!["google_login_start(1)"],
        "only the first (arming) disconnect click happened"
    );
    let sent = completed.disconnect_click(&records, &view);
    assert!(sent.text.contains("запрошено"), "{}", sent.text);
    assert_eq!(records.calls().last().unwrap(), "google_disconnect(gen1)");
}

#[test]
fn google_confirm_disconnect_is_bound_to_the_live_calendar_session_generation() {
    let view = google_view_one();
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.observe(&view);
    state.ensure_selection(&view);

    let armed = state.disconnect_click(&records, &view);
    assert!(armed.text.contains("Подтвердите отключение"), "{}", armed.text);
    let confirm = state
        .google
        .confirm_disconnect
        .clone()
        .expect("armed confirmation");
    assert_eq!(confirm.generation, SessionGeneration::new(1));
    assert!(records.calls().is_empty());

    // The same stable account key with a NEW live generation after reconnect:
    // the armed confirmation is dropped and cannot delete the new session.
    let mut reconnected = view.clone();
    reconnected.google_accounts[0].session = SessionGeneration::new(2);
    reconnected.version = 2;
    state.observe(&reconnected);
    state.ensure_selection(&reconnected);
    assert!(state.google.confirm_disconnect.is_none());
    let armed_again = state.disconnect_click(&records, &reconnected);
    assert!(armed_again.text.contains("Подтвердите отключение"));
    assert!(records.calls().is_empty(), "first click only arms the new session");
    let second = state.disconnect_click(&records, &reconnected);
    assert!(second.text.contains("запрошено"), "{}", second.text);
    assert_eq!(records.calls(), vec!["google_disconnect(gen2)"]);
}

#[test]
fn google_reauth_uses_the_selected_live_session_and_does_not_duplicate() {
    let view = google_view_one();
    let key = gkey("google-sub-A");
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    // A Google-only view falls back to its first Google account (no Yandex).
    state.observe(&view);
    state.ensure_selection(&view);
    assert_eq!(state.google.selected_account.as_ref(), Some(&key));

    let notice = state.google_reauth_start(&records, &view, 5);
    assert_eq!(notice.level, NoticeLevel::Info);
    let sessions = records.google_reauth_sessions.borrow().clone();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].generation, SessionGeneration::new(1));
    assert_eq!(sessions[0].account.as_google(), Some(&key));
    assert_eq!(state.google.login_attempt(), Some(1));

    let done = state
        .observe_google_login(5, &glogin_view(1, false, Some(Ok(key.clone()))))
        .expect("reauthorization receipt");
    assert_eq!(done.level, NoticeLevel::Success);
    assert_eq!(state.google.selected_account.as_ref(), Some(&key));
    assert_eq!(state.google.login_attempt(), None, "one attempt, one account");
}

#[test]
fn google_account_actions_use_each_selected_accounts_own_session() {
    let view = google_view_of(vec![gaccount("sub-1", 11), gaccount("sub-2", 22)]);
    let k1 = gkey("sub-1");
    let k2 = gkey("sub-2");
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google.selected_account = Some(k1.clone());

    state.set_paused(&records, &view, true);
    state.set_interval(&records, &view, "15");
    state.refresh_now(&records, &view);
    state.retry_now(&records, &view);
    assert_eq!(
        records.calls(),
        vec![
            "google_paused(gen11:true)",
            "google_interval(gen11:15)",
            "google_refresh(gen11)",
            "google_retry(gen11)",
        ]
    );

    state.google.selected_account = Some(k2.clone());
    state.google.selected_calendar = None;
    state.set_paused(&records, &view, true);
    state.set_interval(&records, &view, "9");
    assert_eq!(records.calls()[4], "google_paused(gen22:true)");
    assert_eq!(records.calls()[5], "google_interval(gen22:9)");

    let first = state.disconnect_click(&records, &view);
    assert!(
        first.text.contains("Подтвердите отключение: Google-аккаунт №2 «Основной»"),
        "{}",
        first.text
    );
    assert_eq!(records.calls().len(), 6, "first click sends nothing");
    let second = state.disconnect_click(&records, &view);
    assert!(second.text.contains("запрошено"), "{}", second.text);
    assert_eq!(records.calls().last().unwrap(), "google_disconnect(gen22)");
    assert_eq!(state.google.pending_disconnect.as_ref(), Some(&k2));

    let mut after = view.clone();
    after.google_accounts.remove(1);
    let done = state.observe(&after).expect("recorded removal");
    assert_eq!(done.level, NoticeLevel::Success);
    assert!(done.text.contains("Google-аккаунт отключён"));
    assert!(state.google.pending_disconnect.is_none());
    state.ensure_selection(&after);
    assert_eq!(
        state.google.selected_account.as_ref(),
        Some(&k1),
        "the surviving Google account is selected by its stable key"
    );
}

#[test]
fn google_collection_commands_use_the_live_target_and_respect_authorization() {
    let view = google_view_one();
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.observe(&view);
    state.ensure_selection(&view);
    state.google.selected_calendar = Some(gcal_id("work-id"));

    let notice = state.set_selected(&records, &view, true);
    assert!(notice.text.contains("Подключение"), "{}", notice.text);
    assert!(notice.text.contains("запрошено"), "{}", notice.text);
    assert!(!notice.text.contains("появятся на часах"), "{}", notice.text);
    let target = records.google_targets.borrow()[0].clone();
    assert_eq!(Some(&target), state.selected_google_target(&view).as_ref());
    assert_eq!(target.session.generation, SessionGeneration::new(1));
    let CalendarCollectionKey::Google(collection_key) = &target.collection else {
        panic!("Google calendar target required");
    };
    assert_eq!(collection_key.calendar_id().as_str(), "work-id");

    // A revoked account offers re-login, not a refresh command.
    let mut login_required = view.clone();
    login_required.google_accounts[0].auth_state = GoogleAuthState::LoginRequired;
    let before = records.calls().len();
    let notice = state.refresh_now(&records, &login_required);
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert!(notice.text.contains("повторный вход"), "{}", notice.text);
    assert_eq!(records.calls().len(), before);
    let notice = state.retry_now(&records, &login_required);
    assert_eq!(notice.level, NoticeLevel::Warning);
    assert_eq!(records.calls().len(), before);

    // RotationPending with an operation in flight is "updating", not lost.
    let mut pending = view.clone();
    pending.google_accounts[0].auth_state = GoogleAuthState::RotationPending;
    pending.google_accounts[0].in_flight = true;
    let details = google_account_details(&pending.google_accounts[0], 0, pending.sampled_at);
    assert!(details.contains("идёт обновление доступа Google"), "{details}");
    let row = google_account_row(&pending.google_accounts[0], 0, pending.sampled_at);
    assert!(row.contains("обновляется доступ"), "{row}");

    // RotationPending without an operation is the lost result: offer sign-in.
    pending.google_accounts[0].in_flight = false;
    let details = google_account_details(&pending.google_accounts[0], 0, pending.sampled_at);
    assert!(details.contains("результат потерян"), "{details}");
    let row = google_account_row(&pending.google_accounts[0], 0, pending.sampled_at);
    assert!(row.contains("войдите снова"), "{row}");
    let before = records.calls().len();
    let notice = state.refresh_now(&records, &pending);
    assert!(notice.text.contains("Войти в Google снова"), "{}", notice.text);
    assert_eq!(records.calls().len(), before);
}

#[test]
fn google_details_show_full_success_copy_age_retry_and_storage_errors_without_secrets() {
    let mut account = gaccount("secret-sub", 1);
    account.last_full_success = Some(t0() - Duration::from_secs(3600));
    account.last_full_success_age = Some(Duration::from_secs(3600));
    account.retry_after_until = Some(t0() + Duration::from_secs(120));
    account.storage_error = Some(StorageFailure::Save);
    account.error = Some(GoogleAccountError::RefreshTemporary);
    let details = google_account_details(&account, 0, t0());
    for needle in [
        "Последнее полное успешное обновление",
        "Последняя копия",
        "возраст",
        "Ограничение запросов",
        "Ошибка записи",
        "временный отказ",
    ] {
        assert!(details.contains(needle), "{needle}: {details}");
    }
    assert!(!details.contains("secret-sub"));
    assert!(details.contains("через 2 мин"), "{details}");
    let view = google_view_of(vec![account]);
    let alert = storage_alert(&view).expect("Google storage alert");
    assert!(alert.contains("Google-аккаунт №1"), "{alert}");
    assert!(alert.contains("не удалось сохранить"), "{alert}");
    assert!(!alert.contains("secret-sub"));
}

#[test]
fn google_configuration_unavailable_is_settings_not_a_revocation() {
    let config = describe_google_calendar_error(&GoogleCalendarError::ConfigurationUnavailable);
    assert!(config.contains("настройки"), "{config}");
    assert!(config.contains("не отзыв"), "{config}");
    assert!(!config.contains("нужен повторный вход"), "{config}");
    let lost = describe_google_calendar_error(&GoogleCalendarError::AccessLost);
    assert!(lost.contains("отозван"), "{lost}");
    let account = describe_google_account_error(&GoogleAccountError::Calendar(
        GoogleCalendarError::ConfigurationUnavailable,
    ));
    assert!(account.contains("настройки"), "{account}");
    let login = describe_google_login_error(&GoogleLoginError::Configuration(
        GoogleClientConfigError::MissingEnv,
    ));
    assert!(login.contains("не настроен"), "{login}");
    assert!(!login.contains("отозван"), "{login}");
    // The configuration failure is a terminal outcome only for our own
    // attempt; global google_login_view is never turned into a status line.
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google_login_start(&records, 5);
    let notice = state
        .observe_google_login(
            5,
            &glogin_view(
                1,
                false,
                Some(Err(GoogleLoginError::Configuration(
                    GoogleClientConfigError::MissingEnv,
                ))),
            ),
        )
        .expect("own configuration receipt");
    assert!(notice.text.contains("не настроен"), "{}", notice.text);
    assert!(!notice.text.contains("отозван"));
}

#[test]
fn google_visibility_colour_and_thickness_are_one_atomic_appearance_update() {
    let view = google_view_one();
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.observe(&view);
    state.ensure_selection(&view);
    assert_eq!(state.google.selected_account.as_ref(), Some(&gkey("google-sub-A")));
    state.google.selected_calendar = Some(gcal_id("primary-id"));
    assert!(state.selected_google_draft_row(&view).is_some());
    assert!(!state.appearance_draft_differs(&view));

    assert_eq!(state.set_draft_visibility(&view, false).level, NoticeLevel::Info);
    assert!(records.calls().is_empty(), "visibility draft sends nothing");
    assert!(view.google_accounts[0].calendars[0].visible, "the view is untouched");
    state.set_draft_color(&view, [9, 8, 7]);
    state.set_draft_thickness(&view, 7);
    assert!(records.calls().is_empty());
    assert_eq!(
        state.selected_draft_style(&view).map(|(_, style)| style),
        Some(CalendarStyle::new([9, 8, 7], 7))
    );

    let notice = state.save_appearance(&records, &view);
    assert_eq!(notice.level, NoticeLevel::Info);
    assert!(notice.text.contains("запрошено"), "{}", notice.text);
    assert_eq!(records.calls().len(), 1);
    assert!(records.calls()[0].starts_with("appearance("), "{:?}", records.calls());
    let updates = records.appearance_updates();
    assert_eq!(updates.len(), 1);
    let update = &updates[0];
    assert_eq!(update.google_collections.len(), 1);
    assert_eq!(
        update.google_collections[0].target,
        state.selected_google_target(&view).unwrap()
    );
    assert!(!update.google_collections[0].visible);
    assert_eq!(update.google_collections[0].style, CalendarStyle::new([9, 8, 7], 7));
    assert!(update.request > 0);
    assert!(state.appearance_pending.is_some());

    // A refusal receipt keeps the draft and unlocks the controls.
    let mut refused = view.clone();
    refused.appearance_receipt = Some(AppearanceReceipt {
        request: update.request,
        outcome: Err("Календарь не найден.".to_owned()),
    });
    let refused_notice = state.observe(&refused).expect("refusal");
    assert_eq!(refused_notice.level, NoticeLevel::Error);
    assert!(state.appearance_pending.is_none());
    assert_eq!(
        state.selected_google_draft_row(&refused).unwrap().style,
        CalendarStyle::new([9, 8, 7], 7)
    );

    // Queue again and confirm only by the exact request id receipt.
    state.save_appearance(&records, &view);
    let request = state.appearance_pending.as_ref().unwrap().request;
    let mut saved = view.clone();
    saved.appearance_receipt = Some(AppearanceReceipt { request, outcome: Ok(()) });
    let success = state.observe(&saved).expect("success receipt");
    assert_eq!(success.level, NoticeLevel::Success);
    assert!(state.appearance_pending.is_none());
    assert!(!state.appearance_previewing);
    assert_eq!(
        state.selected_google_draft_row(&saved).unwrap().style,
        CalendarStyle::default(),
        "the confirmed draft is reset from the fresh view"
    );
}

#[test]
fn a_new_google_session_generation_resets_its_draft_rows_and_retargets_commands() {
    let view = google_view_one();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.observe(&view);
    state.ensure_selection(&view);
    state.google.selected_calendar = Some(gcal_id("primary-id"));
    state.set_draft_thickness(&view, 8);
    state.set_draft_visibility(&view, false);
    let old_target = state.selected_google_target(&view).unwrap();
    assert_eq!(state.selected_google_draft_row(&view).unwrap().style.thickness, 8);

    let mut next = view.clone();
    next.google_accounts[0].session = SessionGeneration::new(2);
    next.version = 2;
    assert!(state.observe(&next).is_none());
    let new_target = state.selected_google_target(&next).unwrap();
    assert_ne!(old_target, new_target);
    assert_eq!(
        state.selected_google_account(&next).unwrap().account,
        gkey("google-sub-A")
    );
    assert_eq!(
        state.selected_google_draft_row(&next).unwrap().style.thickness,
        4,
        "the old-generation draft row is dropped and rebuilt from the saved view"
    );

    let records = Records::new();
    state.save_appearance(&records, &next);
    assert!(records.calls().is_empty(), "reset draft equals the saved view");
    state.set_draft_thickness(&next, 6);
    state.save_appearance(&records, &next);
    let updates = records.appearance_updates();
    assert_eq!(updates[0].google_collections[0].target, new_target);
    assert_eq!(updates[0].google_collections[0].style.thickness, 6);
}

#[test]
fn a_failed_google_disconnect_can_be_retried_and_deleting_blocks_other_actions() {
    let view = google_view_one();
    let key = gkey("google-sub-A");
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google.selected_account = Some(key.clone());
    let records = Records::new();

    let mut failed = view.clone();
    failed.google_accounts[0].deleting = true;
    failed.google_accounts[0].calendars.clear();
    let notice = state.set_paused(&records, &failed, true);
    assert!(notice.text.contains("уже удаляется"), "{}", notice.text);
    assert!(records.calls().is_empty());

    let notice = state.retry_disconnect(&records, &failed);
    assert!(notice.text.contains("Повтор удаления"), "{}", notice.text);
    assert_eq!(records.calls().last().unwrap(), "google_retry_disconnect(gen1)");
    assert_eq!(state.google.pending_disconnect.as_ref(), Some(&key));

    let mut gone = failed.clone();
    gone.google_accounts.clear();
    let done = state.observe(&gone).expect("recorded retry");
    assert_eq!(done.level, NoticeLevel::Success);
    assert!(state.google.pending_disconnect.is_none());
    assert!(state.google.selected_account.is_none());
}


// ---- T-007 stage 1: real, permanent Yandex and Google pages ----------------

fn mixed_view() -> (ProfileId, CalendarView) {
    let id = ids(&["alice@example.test"])[0];
    let mut view = view_of(vec![profile(id, "alice@example.test")]);
    view.google_accounts = google_view_one().google_accounts;
    (id, view)
}

#[test]
fn page_switch_is_pure_and_keeps_both_selections_drafts_and_login_watch() {
    let (id, view) = mixed_view();
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&view);
    state.ensure_selection(&view);
    assert_eq!(state.page, CalendarPage::Yandex);

    // BOTH pages keep their own selection at the same time.
    assert_eq!(
        state.selected_account.as_ref().unwrap().login(),
        "alice@example.test"
    );
    assert_eq!(state.google.selected_account.as_ref(), Some(&gkey("google-sub-A")));
    state.selected_calendar = Some(url("alice/main/"));
    state.google.selected_calendar = Some(gcal_id("primary-id"));

    // Both pages edit the ONE shared draft, but each shows its OWN row.
    assert_eq!(state.set_draft_visibility(&view, false).level, NoticeLevel::Info);
    state.set_page(CalendarPage::Google);
    assert!(records.calls().is_empty(), "the tab switch queues no command");
    assert_eq!(
        state.selected_draft_style(&view).map(|(visible, _)| visible),
        Some(true),
        "the Google page shows its own row, not the hidden Yandex draft row"
    );
    state.set_draft_thickness(&view, 7);
    assert_eq!(state.selected_google_draft_row(&view).unwrap().style.thickness, 7);
    assert!(!state.selected_draft_row(&view).unwrap().visible);
    state.set_page(CalendarPage::Yandex);
    assert_eq!(
        state.selected_draft_style(&view).map(|(visible, _)| visible),
        Some(false),
        "the Yandex page kept its own row and the shared draft"
    );
    assert_eq!(
        state.selected_draft_row(&view).unwrap().style.thickness,
        CalendarStyle::default().thickness,
        "the Google thickness edit did not retarget the Yandex row"
    );

    // The active page, not "who happens to be selected", routes a command.
    state.set_paused(&records, &view, true);
    assert_eq!(records.calls().last().unwrap(), &format!("paused({}:true)", id.get()));
    state.set_page(CalendarPage::Google);
    state.set_paused(&records, &view, true);
    assert_eq!(records.calls().last().unwrap(), "google_paused(gen1:true)");
    assert_eq!(records.calls().len(), 2);
    state.set_page(CalendarPage::Yandex);
    assert_eq!(state.selected_account.as_ref().unwrap().login(), "alice@example.test");
    assert_eq!(state.google.selected_account.as_ref(), Some(&gkey("google-sub-A")));

    // A page switch never loses the own Google sign-in watch: switching away
    // and back still allows Cancel for the very same attempt/generation.
    state.set_page(CalendarPage::Google);
    state.google_login_start(&records, 7);
    assert_eq!(state.google.login_attempt(), Some(1));
    state.set_page(CalendarPage::Yandex);
    assert!(state.google_login_watch_active_for(7), "the watch survives the tab");
    assert!(state
        .google_login_progress_text(7, &glogin_view(1, true, None))
        .is_some());
    state.set_page(CalendarPage::Google);
    let cancelled = state.google_cancel_login_click(7);
    assert_eq!(cancelled.level, NoticeLevel::Info);
    assert!(cancelled.text.contains("отменён"), "{}", cancelled.text);
    assert_eq!(state.google.login_attempt(), None);
}

#[test]
fn page_notices_and_storage_alerts_never_leak_between_pages() {
    let (_id, mut view) = mixed_view();
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&view);
    state.ensure_selection(&view);

    state.set_paused(&records, &view, true);
    let yandex_text = state.notice().unwrap().text.clone();
    assert!(state.notice_for(CalendarPage::Google).is_none());
    state.set_page(CalendarPage::Google);
    assert!(state.notice().is_none(), "a Yandex notice is not rendered on Google");

    state.google_login_start(&records, 1);
    let google_text = state.notice().unwrap().text.clone();
    assert_ne!(google_text, yandex_text);
    assert!(state.notice_for(CalendarPage::Yandex).unwrap().text == yandex_text);
    state.set_page(CalendarPage::Yandex);
    assert_eq!(state.notice().unwrap().text, yandex_text);
    assert_eq!(state.notice_for(CalendarPage::Google).unwrap().text, google_text);

    // Asynchronous Google receipts also land on the Google page only, even
    // while the other page is active.
    state.set_page(CalendarPage::Yandex);
    let outcome = state.observe_google_login(
        1,
        &glogin_view(1, false, Some(Ok(gkey("google-sub-A")))),
    );
    assert!(outcome.is_some());
    assert_eq!(state.notice().unwrap().text, yandex_text);
    assert!(state
        .notice_for(CalendarPage::Google)
        .unwrap()
        .text
        .contains("Вход Google завершён"));

    // Storage failures of one provider's account stay on its own page.
    view.profiles[0].storage_error = Some(StorageFailure::Save);
    view.google_accounts[0].storage_error = Some(StorageFailure::Save);
    let yandex_alert = provider_storage_alert(&view, CalendarPage::Yandex).unwrap();
    let google_alert = provider_storage_alert(&view, CalendarPage::Google).unwrap();
    assert!(yandex_alert.contains("alice@example.test"), "{yandex_alert}");
    assert!(!yandex_alert.contains("Google-аккаунт"), "{yandex_alert}");
    assert!(google_alert.contains("Google-аккаунт №1"), "{google_alert}");
    assert!(!google_alert.contains("alice@example.test"), "{google_alert}");

    // Each page has its own explicit empty state.
    let empty = view_of(Vec::new());
    assert!(page_empty_text(CalendarPage::Yandex, &empty).contains("Аккаунтов Яндекса пока нет"));
    assert!(page_empty_text(CalendarPage::Google, &empty).contains("Google-аккаунтов пока нет"));
}

#[test]
fn calendar_rows_distinguish_loading_empty_week_hidden_and_error() {
    let mut main = collection("alice/main/", Some("Основной"), true);
    main.status = CollectionStatus::InFlight;
    assert!(collection_row(&main, t0()).contains("загрузка идёт"));
    main.status = CollectionStatus::Waiting;
    assert!(collection_row(&main, t0()).contains("ожидает загрузки"));
    main.status = CollectionStatus::Ready;
    main.snapshot = Some(SnapshotView { fetched_at: t0(), events: Arc::from(Vec::new()) });
    let empty_week = collection_row(&main, t0());
    assert!(empty_week.contains("событий на этой неделе нет"), "{empty_week}");
    main.visible = false;
    assert!(collection_row(&main, t0()).contains("скрыт на часах"));
    main.visible = true;
    main.status = CollectionStatus::Failed;
    main.error = Some(CalendarError::RateLimited { status: 429, retry_after: None });
    let failed = collection_row(&main, t0());
    assert!(failed.contains("ошибка обновления"), "{failed}");
    assert!(failed.contains("ограничил частоту запросов"), "{failed}");
    assert!(failed.contains("показана прежняя копия"), "{failed}");

    let mut google = gcalendar("primary-id", Some("Основной"), true);
    google.status = CollectionStatus::InFlight;
    assert!(google_collection_row(&google, t0()).contains("загрузка идёт"));
    google.status = CollectionStatus::Ready;
    google.week = Some(*moscow_zone().calendar_week());
    google.instances = Arc::from(Vec::new());
    let empty_week = google_collection_row(&google, t0());
    assert!(empty_week.contains("событий на этой неделе нет"), "{empty_week}");
    google.visible = false;
    assert!(google_collection_row(&google, t0()).contains("скрыт на часах"));
    google.visible = true;
    google.status = CollectionStatus::Failed;
    google.error = Some(GoogleCalendarError::RateLimited { retry_after: None });
    let failed = google_collection_row(&google, t0());
    assert!(failed.contains("ошибка: Google ограничил частоту запросов"), "{failed}");
    assert!(failed.contains("показана прежняя копия"), "{failed}");
}

#[test]
fn explicit_calendar_button_states_follow_the_selected_row_without_promising() {
    let (_id, view) = mixed_view();
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&view);
    state.ensure_selection(&view);
    assert_eq!(state.selected_subscription(&view), None, "no row selected yet");

    state.selected_calendar = Some(url("alice/main/"));
    assert_eq!(state.selected_subscription(&view), Some(true));
    let notice = state.set_selected(&records, &view, false);
    assert!(notice.text.contains("Отключение"), "{}", notice.text);
    assert!(notice.text.contains("запрошено"), "{}", notice.text);
    assert!(!notice.text.contains("отключён от подписки"), "{}", notice.text);
    assert_eq!(
        records.calls(),
        vec![format!("selected({}:{}:false)", records_calls_id(&view), url("alice/main/").path())]
    );

    // A view where the same row is subscribed=false: the pending button now
    // says "Подключить календарь" and the same state transition is sent.
    let mut unsubscribed = view.clone();
    unsubscribed.profiles[0].collections[0].selected = false;
    unsubscribed.profiles[0].collections[0].status = CollectionStatus::NotSelected;
    assert_eq!(state.selected_subscription(&unsubscribed), Some(false));
    let records = Records::new();
    let notice = state.set_selected(&records, &unsubscribed, true);
    assert!(notice.text.contains("Подключение"), "{}", notice.text);
    assert!(notice.text.contains("запрошено"), "{}", notice.text);
    assert!(!notice.text.contains("появятся на часах"), "{}", notice.text);
    assert_eq!(
        records.calls()[0],
        format!("selected({}:{}:true)", records_calls_id(&view), url("alice/main/").path())
    );

    state.set_page(CalendarPage::Google);
    state.google.selected_calendar = Some(gcal_id("primary-id"));
    assert_eq!(state.selected_subscription(&view), Some(true));
    let notice = state.set_selected(&records, &view, false);
    assert!(notice.text.contains("Отключение"), "{}", notice.text);
    assert!(!notice.text.contains("отключён от подписки"), "{}", notice.text);
    assert_eq!(records.calls().last().unwrap(), "google_selected(gen1:false)");
}

fn records_calls_id(view: &CalendarView) -> u64 {
    view.profiles[0].profile.unwrap().get()
}


// ---- T-002/007 stage 2: explicit Desktop JSON setup on the Google page -----

#[test]
fn hidden_page_commands_are_refused_by_the_on_click_guard_including_default_enter() {
    // ID_CONNECT is the dialog's BS_DEFPUSHBUTTON: Enter on Google would send
    // it unless the guard refused it.
    assert!(command_allowed_on_page(CalendarPage::Yandex, ID_CONNECT));
    assert!(!command_allowed_on_page(CalendarPage::Google, ID_CONNECT));
    for id in [ID_GOOGLE_LOGIN, ID_GOOGLE_REAUTH, ID_GOOGLE_CANCEL_LOGIN, ID_GOOGLE_SETUP] {
        assert!(!command_allowed_on_page(CalendarPage::Yandex, id), "hidden Google id {id}");
        assert!(command_allowed_on_page(CalendarPage::Google, id), "Google id {id}");
    }
    for id in [
        ID_PAGE_YANDEX, ID_PAGE_GOOGLE, ID_SUBSCRIBE, ID_REFRESH, ID_DISCONNECT, IDCANCEL,
    ] {
        assert!(command_allowed_on_page(CalendarPage::Yandex, id), "shared id {id}");
        assert!(command_allowed_on_page(CalendarPage::Google, id), "shared id {id}");
    }
}

#[test]
fn leaving_a_page_disarms_its_delete_confirmation() {
    let (_id, view) = mixed_view();
    let records = Records::new();
    let mut state = DialogState::default();
    state.observe(&view);
    state.ensure_selection(&view);

    state.set_page(CalendarPage::Google);
    let armed = state.disconnect_click(&records, &view);
    assert!(armed.text.contains("Подтвердите отключение"), "{}", armed.text);
    assert!(state.google.confirm_disconnect.is_some());
    state.set_page(CalendarPage::Yandex);
    assert!(state.google.confirm_disconnect.is_none(), "leaving Google disarms it");
    state.set_page(CalendarPage::Google);
    assert!(state.google.confirm_disconnect.is_none(), "one click after return only arms");
    let again = state.disconnect_click(&records, &view);
    assert!(again.text.contains("Подтвердите отключение"), "{}", again.text);
    assert!(records.calls().is_empty(), "no delete was sent by the page change");
    state.set_page(CalendarPage::Yandex);

    let armed_yandex = state.disconnect_click(&records, &view);
    assert!(armed_yandex.text.contains("Подтвердите отключение"), "{}", armed_yandex.text);
    assert!(state.confirm_disconnect.is_some());
    state.set_page(CalendarPage::Google);
    assert!(state.confirm_disconnect.is_none(), "leaving Yandex disarms it");
    assert!(records.calls().is_empty());
}

#[test]
fn google_setup_button_text_and_restart_notice_are_explicit() {
    assert_eq!(GOOGLE_SETUP_LABEL, "Выбрать JSON клиента…");
    for needle in [
        "Один раз",
        "JSON OAuth-клиента Desktop",
        "Google Cloud",
        "Подключить Google…",
        "браузер",
    ] {
        assert!(GOOGLE_SETUP_HINT.contains(needle), "{needle}: {}", GOOGLE_SETUP_HINT);
    }

    let first = google_setup_saved_notice(false);
    assert_eq!(first.level, NoticeLevel::Success);
    assert!(first.text.contains("Подключить Google…"), "{}", first.text);
    assert!(!first.text.contains("перезапустите"), "{}", first.text);
    let restart = google_setup_saved_notice(true);
    assert_eq!(restart.level, NoticeLevel::Warning);
    assert!(restart.text.contains("перезапустите W-Clock"), "{}", restart.text);
    assert!(restart.text.contains("прежний клиент"), "{}", restart.text);

    // Without setup / after a bad JSON, the dialog text points to the button
    // instead of demanding an environment variable.
    let login = describe_google_login_error(&GoogleLoginError::Configuration(
        GoogleClientConfigError::MissingEnv,
    ));
    assert!(login.contains("Выбрать JSON клиента…"), "{login}");
    assert!(login.contains("Подключить Google…"), "{login}");
    assert!(!login.contains("W_CLOCK_GOOGLE_CLIENT_FILE"), "{login}");
    let calendar = describe_google_calendar_error(&GoogleCalendarError::ConfigurationUnavailable);
    assert!(calendar.contains("Выбрать JSON клиента…"), "{calendar}");
    let setup = crate::google::GoogleClientSetupError::Unc.to_string();
    assert!(setup.contains("UNC"), "{setup}");
}


// ---- T-002/007 header hint: login progress, early/terminal result ----------

#[test]
fn google_header_hint_shows_progress_early_refusal_cancel_retry_and_result() {
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    let generation = 11;
    let idle = glogin_view(0, false, None);
    assert_eq!(state.google_setup_hint_text(generation, &idle), GOOGLE_SETUP_HINT);

    // Button/menu start: the handle exists immediately. The top hint shows a
    // neutral wait later, never a browser promise before the worker ran.
    let started = state.google_login_start(&records, generation);
    assert!(started.text.contains("запускается"), "{}", started.text);
    assert!(!started.text.contains("браузер"), "{}", started.text);
    let progress = glogin_view(1, true, None);
    records.google_view.replace(progress.clone());
    let hint = state.google_setup_hint_text(generation, &progress);
    assert_eq!(hint, "Вход Google: ожидается подтверждение…");
    assert!(!hint.contains("браузер"));
    assert_eq!(state.google_setup_hint_text(generation + 1, &progress), GOOGLE_SETUP_HINT);

    // Early refusal from a second click/start while an attempt is in progress.
    let busy = state.google_login_start(&records, generation);
    assert!(busy.text.contains("уже выполняется"), "{}", busy.text);
    assert_eq!(state.google_setup_hint_text(generation, &progress), busy.text);

    // Cancel drops the watch and the SAME top hint says the result.
    let cancelled = state.google_cancel_login_click(generation);
    assert!(cancelled.text.contains("отменён"), "{}", cancelled.text);
    assert_eq!(state.google_setup_hint_text(generation, &progress), "Вход Google отменён.");
    assert_eq!(state.google.login_attempt(), None);
    assert_eq!(google_login_hint_error(&GoogleLoginError::Cancelled), "Вход Google отменён.");

    // Repeat after cancellation: the previous result is replaced by progress.
    records.google_view.replace(glogin_view(
        1,
        false,
        Some(Err(GoogleLoginError::Cancelled)),
    ));
    let repeated = state.google_login_start(&records, generation);
    assert!(repeated.text.contains("запускается"), "{}", repeated.text);
    let retry_progress = glogin_view(2, true, None);
    assert_eq!(
        state.google_setup_hint_text(generation, &retry_progress),
        "Вход Google: ожидается подтверждение…"
    );

    // A terminal receipt is consumed on the very next refresh (no 250 ms tick
    // needed) and immediately becomes the top hint result.
    let done = glogin_view(2, false, Some(Ok(gkey("google-sub-A"))));
    let notice = state
        .observe_google_login(generation, &done)
        .expect("own terminal success");
    assert_eq!(notice.level, NoticeLevel::Success);
    assert_eq!(
        state.google_setup_hint_text(generation, &done),
        "Вход Google завершён: доступ сохранён."
    );
    assert!(!state.google_login_watch_active_for(generation));
}

#[test]
fn google_header_hint_shows_exact_missing_configuration_refusal_and_no_foreign_notice() {
    let records = Records::new();
    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    let generation = 3;
    state.google_login_start(&records, generation);
    let terminal = glogin_view(
        1,
        false,
        Some(Err(GoogleLoginError::Configuration(
            GoogleClientConfigError::MissingEnv,
        ))),
    );
    let notice = state
        .observe_google_login(generation, &terminal)
        .expect("terminal configuration receipt");
    assert_eq!(notice.level, NoticeLevel::Error);
    assert_eq!(state.google_setup_hint_text(generation, &terminal), GOOGLE_CONFIG_REFUSAL_HINT);
    assert_eq!(
        GOOGLE_CONFIG_REFUSAL_HINT,
        "Вход не начат. Сначала нажмите „Выбрать JSON клиента…“ — нужен OAuth-клиент Desktop из Google Cloud."
    );
    assert!(!GOOGLE_CONFIG_REFUSAL_HINT.contains("браузер"));
    assert!(!GOOGLE_CONFIG_REFUSAL_HINT.contains("W_CLOCK_GOOGLE_CLIENT_FILE"));

    // Any configuration failure points at the JSON button.
    for error in [
        GoogleClientConfigError::MissingEnv,
        GoogleClientConfigError::InvalidJson,
        GoogleClientConfigError::SavedPathInvalid,
    ] {
        assert_eq!(
            google_login_hint_error(&GoogleLoginError::Configuration(error)),
            GOOGLE_CONFIG_REFUSAL_HINT
        );
    }
    assert!(google_login_hint_error(&GoogleLoginError::TimedOut).contains("не завершён"));

    // A generic notice from another action must not be mixed into this hint.
    state.set_notice(Notice::warning("Пауза включена: сообщение другого действия."));
    assert_eq!(state.google_setup_hint_text(generation, &terminal), GOOGLE_CONFIG_REFUSAL_HINT);
    assert!(state.notice().unwrap().text.contains("другого действия"));

    // Even a clean state with only a foreign notice keeps the static setup help.
    let mut fresh = DialogState::default();
    fresh.page = CalendarPage::Google;
    fresh.set_notice(Notice::warning("Постороннее сообщение."));
    assert_eq!(
        fresh.google_setup_hint_text(1, &glogin_view(0, false, None)),
        GOOGLE_SETUP_HINT
    );
}

#[test]
fn google_setup_saved_hints_show_result_or_restart_in_the_existing_hint_field() {
    let first = google_setup_saved_hint(false);
    let restart = google_setup_saved_hint(true);
    assert!(first.contains("JSON клиента Desktop сохранён"), "{first}");
    assert!(first.contains("Подключить Google…"), "{first}");
    assert!(restart.contains("Перезапустите W-Clock"), "{restart}");
    assert!(!restart.contains("браузер"), "{restart}");

    let mut state = DialogState::default();
    state.page = CalendarPage::Google;
    state.google_hint = Some(first.to_owned());
    assert_eq!(state.google_setup_hint_text(1, &glogin_view(0, false, None)), first);
    state.google_hint = Some(restart.to_owned());
    assert_eq!(state.google_setup_hint_text(1, &glogin_view(0, false, None)), restart);
}

#[test]
fn calendar_window_has_no_ring_appearance_controls_and_points_to_schedules() {
    assert!(
        CALENDAR_STYLE_MOVED_HINT.contains("Расписаниях"),
        "{}",
        CALENDAR_STYLE_MOVED_HINT
    );
    assert!(CALENDAR_HINT.contains("Расписания"), "{}", CALENDAR_HINT);
    let removed = [
        ID_VISIBLE,
        ID_COLOR,
        ID_THICKNESS_DEC,
        ID_THICKNESS_INC,
        ID_GAP_DEC,
        ID_GAP_INC,
        ID_DAYS_INSIDE,
        ID_DAYS_OUTSIDE,
        ID_PREVIEW_APPEARANCE,
        ID_APPLY_APPEARANCE,
    ];
    for page in [CalendarPage::Yandex, CalendarPage::Google] {
        for id in removed {
            assert!(moved_calendar_style_command(id), "{id}");
            assert!(
                !command_allowed_on_page(page, id),
                "{page:?} must refuse the moved command {id}"
            );
        }
        // Subscription and cancel remain part of the connection window.
        for id in [ID_SUBSCRIBE, IDCANCEL] {
            assert!(command_allowed_on_page(page, id), "{page:?} {id}");
        }
    }
}
