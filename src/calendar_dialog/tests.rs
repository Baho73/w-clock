//! Deterministic, window-free tests of the calendar account dialog model:
//! local fixtures only (hand-built CalendarView values and a recording
//! CalendarCommands fake). No network, no real profiles, no window creation.

use super::*;

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use w_clock::schedule::Date as ScheduleDate;
use w_clock_calendar::{
    CalendarError, CalendarStore, Credentials, HttpRequest, HttpResponse, ProfileId,
    Transport, TransportError, UrlRejection,
};

use crate::calendar_sync::coordinator::{
    CalendarView, CollectionStatus, CollectionView, CommandRejected, ProfileView, StorageFailure,
    ViewNotice,
};
use crate::calendar_sync::zone::{
    CalendarZone, CalendarZoneCache, WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable,
};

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
        notice: None,
    }
}

#[derive(Default)]
struct Records {
    calls: RefCell<Vec<String>>,
    reject: Option<CommandRejected>,
    appearance_updates: RefCell<Vec<AppearanceUpdate>>,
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
    assert!(state.notice.as_ref().unwrap().text.contains("полный адрес"));
    let attempt = state.attempt_login(&records, &v, "alice@example.test", "");
    assert!(matches!(attempt, LoginAttempt::Invalid(_)));
    assert!(records.calls().is_empty());
    assert!(state.notice.as_ref().unwrap().text.contains("пароль приложения"));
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
    let notice = state.notice.as_ref().unwrap();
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
    let queue_text = state.notice.as_ref().unwrap().text.clone();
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
    assert_eq!(state.notice.as_ref().unwrap().text, queue_text);
    assert!(!state.notice.as_ref().unwrap().text.contains("Вход выполнен"));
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
    let queue_text = state.notice.as_ref().unwrap().text.clone();

    p.authorized = false;
    p.last_error = Some(CalendarError::Unauthorized);
    v.profiles = vec![p.clone()];
    assert!(state.observe(&v).is_none());
    assert_eq!(state.notice.as_ref().unwrap().text, queue_text);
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
    assert_eq!(state.notice.as_ref().unwrap().text, queue_text);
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
    assert!(state.notice.as_ref().unwrap().text.contains("переполнена"));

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
    assert!(!format!("{:?}", state.notice).contains("alice@example.test"));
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
    assert!(state.notice.as_ref().unwrap().text.contains("Подтвердите"));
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
    for dpi in [96u32, 120, 144, 192] {
        for outer_dip in [660i32, 700, 800] {
            // A title bar + frame is at least ~39 DIP at 96 DPI. Subtract a
            // conservative 48 DIP so the numbers describe the CLIENT area of
            // the real window, not the outer window rectangle.
            let client_h = scale_dip(outer_dip - 48, dpi);
            let s = |d: i32| scale_dip(d, dpi);
            let heights = layout_list_heights(client_h, dpi);
            assert!(heights.accounts >= s(44), "{dpi}/{outer_dip}: {heights:?}");
            assert!(heights.info >= s(44), "{dpi}/{outer_dip}: {heights:?}");
            assert!(heights.calendars >= s(44), "{dpi}/{outer_dip}: {heights:?}");
            let virtual_h = dialog_content_height(client_h, dpi);
            assert_eq!(virtual_h, client_h.max(s(DIALOG_MIN_CONTENT_HEIGHT_DIP)));
            if outer_dip == 800 {
                assert_eq!(virtual_h, client_h, "the default 800-DIP window needs no scrolling");
            } else {
                // 660/700-DIP windows now show the dialog's own scrollbar: no
                // control is squeezed, hidden or overlapped at small heights.
                assert!(virtual_h > client_h, "{dpi}/{outer_dip}: must scroll, not squeeze");
            }

            let gap = s(6);
            let button_h = s(28);
            let label_h = s(20);
            let accounts_label_end = s(8) + s(38) + s(24) + gap + s(24) + gap + s(36)
                + button_h + gap + label_h;
            let (_after_accounts_label, bottom) = layout_fixed_height(dpi);
            assert!(
                bottom >= appearance_block_height(dpi),
                "the shared appearance block is fully inside the fixed bottom budget"
            );
            let calendars_top = accounts_label_end
                + heights.accounts + gap
                + heights.info + gap
                + 2 * (button_h + gap)
                + label_h;
            let calendars_bottom = calendars_top + heights.calendars;
            // The list ends exactly above the appearance block; its last pixel
            // is reusable in the virtual content, never inside the block.
            assert_eq!(calendars_bottom, virtual_h - bottom);
            assert_eq!(
                appearance_block_height(dpi),
                label_h + gap + s(24) + gap + s(24) + gap + button_h
            );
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
    let heights = layout_list_heights(client_h, dpi);
    assert!(heights.accounts >= scale_dip(44, dpi));
    assert!(heights.info >= scale_dip(44, dpi));
    assert!(heights.calendars >= scale_dip(44, dpi));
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
    assert!(state.notice.as_ref().unwrap().text.contains("запрошено"));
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
    id: ProfileId,
    href: &Url,
) -> CalendarView {
    let mut after = before.clone();
    after.profiles[0].collections[0].visible = false;
    let principal = after.profiles[0].principal.clone().unwrap();
    after
        .styles
        .push(crate::calendar_sync::appearance::CalendarStyleView {
            profile: id,
            principal,
            href: href.clone(),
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
    state.observe(&v);
    state.set_draft_gap(&v, 3);
    let notice = state.save_appearance(&records, &v);
    assert_eq!(notice.level, NoticeLevel::Error);
    assert!(!notice.text.contains("сохранено"), "{}", notice.text);
    assert!(state.appearance_pending.is_none());
    assert_eq!(state.appearance_draft.as_ref().unwrap().appearance.gap, 3);
}
