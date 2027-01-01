use super::google_store::*;
use super::*;
use crate::google::{
    GoogleAccessRole, GoogleBoundTokens, GoogleCalendar, GoogleCalendarError, GoogleTokenSet,
    GOOGLE_SCOPES,
};
use super::coordinator::{GoogleDatedInstance, GoogleInstanceTime};
use super::vault::{LEGACY_APPEARANCE_VAULT_VERSION, LEGACY_VAULT_VERSION};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use url::Url;
use w_clock_calendar::{
    CalendarCollection, CalendarEvent, CalendarQueryResult, CalendarWeek, Credentials, HttpRequest,
    HttpResponse, ProfileId, Transport, TransportError, YandexDiscovery,
};

const SUB_A: &str = "google-sub-Abc/123";
const SUB_B: &str = "google-sub-Other-456";
const CLIENT: &str = "client-id-123.apps.googleusercontent.com";
const OTHER_CLIENT: &str = "client-id-999.apps.googleusercontent.com";
const CAL_MAIN: &str = "owner@example.test";
const CAL_WORK: &str = "Team/Abc";
const CAL_NEW: &str = "new-calendar";
const ACCESS_A: &str = "fake-access-token-A-SECRET";
const REFRESH_A: &str = "fake-refresh-token-A-SECRET";
const ACCESS_B: &str = "fake-access-token-B-SECRET";
const REFRESH_B: &str = "fake-refresh-token-B-SECRET";
const ACCESS_2: &str = "fake-access-token-A2-SECRET";
const REFRESH_2: &str = "fake-refresh-token-A2-SECRET";
const SECRET_TITLE: &str = "SECRET-GOOGLE-TITLE-DO-NOT-LOG";
const SECRET_TITLE_2: &str = "SECRET-GOOGLE-TITLE-2-DO-NOT-LOG";
const SECRET_LOCATION: &str = "SECRET-GOOGLE-LOCATION-DO-NOT-LOG";
const SECRET_CALENDAR_NAME: &str = "SECRET-GOOGLE-CALENDAR-NAME";
const SECRET_YANDEX_TITLE: &str = "SECRET-YANDEX-TITLE-DO-NOT-LOG";
const YANDEX_LOGIN: &str = "alice@example.test";
const YANDEX_PASSWORD: &str = "fake-application-password-not-a-secret";

struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        panic!("Google storage tests must never touch the network");
    }
}

fn transport() -> Arc<dyn Transport> {
    Arc::new(NoTransport)
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "w-clock-google-vault-{}-{label}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn vault_path(&self) -> PathBuf {
        self.path.join(VAULT_FILE_NAME)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn now(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn week_moscow() -> CalendarWeek {
    CalendarWeek::from_monday(
        NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        "Europe/Moscow".parse().unwrap(),
    )
    .unwrap()
}

fn week_berlin() -> CalendarWeek {
    CalendarWeek::from_monday(
        NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        "Europe/Berlin".parse().unwrap(),
    )
    .unwrap()
}

fn week_next() -> CalendarWeek {
    CalendarWeek::from_monday(
        NaiveDate::from_ymd_opt(2027, 1, 4).unwrap(),
        "Europe/Moscow".parse().unwrap(),
    )
    .unwrap()
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|part| part == needle)
}

fn google_sub(value: &str) -> GoogleSub {
    GoogleSub::new(value).unwrap()
}

fn google_client(value: &str) -> GoogleClientId {
    GoogleClientId::new(value).unwrap()
}

fn calendar_id(value: &str) -> GoogleCalendarId {
    GoogleCalendarId::new(value).unwrap()
}

fn account_key(sub: &str) -> GoogleAccountKey {
    GoogleAccountKey::new(google_sub(sub))
}

fn google_calendar_key(account: &GoogleAccountKey, calendar: &str) -> GoogleCalendarKey {
    GoogleCalendarKey::new(account.clone(), calendar_id(calendar))
}

fn token_set(access: &str, refresh: Option<&str>, issued_at: SystemTime) -> GoogleTokenSet {
    GoogleTokenSet::from_stored(
        access.to_owned(),
        refresh.map(str::to_owned),
        3600,
        GOOGLE_SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
        issued_at,
    )
    .unwrap()
}

fn bound_tokens(
    sub: &str,
    client: &str,
    access: &str,
    refresh: Option<&str>,
    issued_at: SystemTime,
) -> GoogleBoundTokens {
    GoogleBoundTokens::new(
        GoogleTokenBinding::new(google_client(client), google_sub(sub)),
        token_set(access, refresh, issued_at),
    )
}

fn token_a() -> GoogleBoundTokens {
    bound_tokens(SUB_A, CLIENT, ACCESS_A, Some(REFRESH_A), now(10))
}

fn token_a2() -> GoogleBoundTokens {
    bound_tokens(SUB_A, CLIENT, ACCESS_2, Some(REFRESH_2), now(300))
}

fn token_b() -> GoogleBoundTokens {
    bound_tokens(SUB_B, CLIENT, ACCESS_B, Some(REFRESH_B), now(20))
}

fn listed_calendar(id: &str, name: &str) -> GoogleCalendar {
    GoogleCalendar {
        id: calendar_id(id),
        display_name: Some(name.to_owned()),
        access_role: GoogleAccessRole::Owner,
        hidden: false,
        selected: false,
        primary: false,
        deleted: false,
        time_zone: Some("Europe/Moscow".to_owned()),
    }
}

fn timed_instance(id: &str, title: &str, start_seconds: i64) -> GoogleDatedInstance {
    let start = DateTime::<Utc>::from_timestamp(start_seconds, 0).unwrap();
    GoogleDatedInstance {
        event_id: GoogleEventId::new(id).unwrap(),
        title: title.to_owned(),
        location: Some(SECRET_LOCATION.to_owned()),
        time: GoogleInstanceTime::Utc {
            start,
            end: start + ChronoDuration::hours(1),
        },
        transparent: false,
        tentative: false,
    }
}

fn all_day_instance(id: &str, title: &str) -> GoogleDatedInstance {
    GoogleDatedInstance {
        event_id: GoogleEventId::new(id).unwrap(),
        title: title.to_owned(),
        location: None,
        time: GoogleInstanceTime::LocalDate {
            start_date: NaiveDate::from_ymd_opt(2026, 12, 29).unwrap(),
            end_date: NaiveDate::from_ymd_opt(2026, 12, 30).unwrap(),
        },
        transparent: false,
        tentative: false,
    }
}

fn week_start_seconds(week: &CalendarWeek) -> i64 {
    week.start_utc().timestamp() + 9 * 3600
}

fn seed_google(vault: &mut CalendarVault) -> GoogleAccountKey {
    let key = vault.google_connect(token_a()).unwrap();
    vault
        .google_install_calendars(
            &key,
            vec![
                listed_calendar(CAL_MAIN, SECRET_CALENDAR_NAME),
                listed_calendar(CAL_WORK, "SECRET-GOOGLE-WORK-NAME"),
            ],
        )
        .unwrap();
    for calendar in [CAL_MAIN, CAL_WORK] {
        vault
            .google_set_calendar_selected(&google_calendar_key(&key, calendar), true)
            .unwrap();
    }
    key
}

fn load_ok(
    vault: &mut CalendarVault,
    key: &GoogleAccountKey,
    calendar: &str,
    week: &CalendarWeek,
    instances: Vec<GoogleDatedInstance>,
    at: SystemTime,
) -> GoogleCalendarCompletion {
    let ticket = vault
        .begin_google_calendar_refresh(key, &calendar_id(calendar), week)
        .unwrap();
    vault
        .complete_google_calendar_refresh(ticket, Ok(instances), at)
        .unwrap()
}

fn seed_google_snapshots(vault: &mut CalendarVault) -> GoogleAccountKey {
    let key = seed_google(vault);
    let week = week_moscow();
    let base = week_start_seconds(&week);
    load_ok(
        vault,
        &key,
        CAL_MAIN,
        &week,
        vec![
            timed_instance("event-1", SECRET_TITLE, base),
            all_day_instance("event-2", SECRET_TITLE_2),
        ],
        now(110),
    );
    load_ok(
        vault,
        &key,
        CAL_WORK,
        &week,
        vec![timed_instance("event-w", "SECRET-WORK-TITLE", base + 3600)],
        now(111),
    );
    key
}

fn yandex_principal() -> Url {
    Url::parse("https://caldav.yandex.ru/principals/alice%40example.test/").unwrap()
}

fn yandex_main() -> Url {
    Url::parse("https://caldav.yandex.ru/calendars/alice%40example.test/main/").unwrap()
}

fn seed_yandex(vault: &mut CalendarVault) -> (ProfileId, ProfileKey) {
    let id = vault
        .login(Credentials::new(YANDEX_LOGIN, YANDEX_PASSWORD).unwrap())
        .unwrap();
    let key = vault.profile_key(id).unwrap();
    let discovery = YandexDiscovery {
        principal: yandex_principal(),
        home_set: Url::parse("https://caldav.yandex.ru/calendars/").unwrap(),
        calendars: vec![CalendarCollection {
            href: yandex_main(),
            display_name: Some("SECRET-YANDEX-DISPLAY".to_owned()),
        }],
    };
    let ticket = vault.begin_discovery(id, now(1)).unwrap();
    vault.complete_discovery(ticket, Ok(discovery), now(1)).unwrap();
    vault.set_selected(id, &yandex_main(), true).unwrap();
    let week = week_moscow();
    let start = DateTime::<Utc>::from_timestamp(week_start_seconds(&week), 0).unwrap();
    let ticket = vault.begin_refresh(id, &yandex_main(), &week, now(2)).unwrap();
    vault
        .complete(
            ticket,
            Ok(CalendarQueryResult {
                week,
                events: vec![CalendarEvent {
                    uid: "yandex-uid".to_owned(),
                    recurrence_id: None,
                    title: SECRET_YANDEX_TITLE.to_owned(),
                    location: None,
                    start,
                    end: start + ChronoDuration::hours(1),
                    all_day: false,
                    start_date: None,
                    end_date: None,
                    transparent: false,
                    tentative: false,
                }],
            }),
            now(2),
        )
        .unwrap();
    (id, key)
}

fn set_yandex_style(vault: &mut CalendarVault, id: ProfileId) {
    let update = AppearanceUpdate {
        request: 1,
        appearance: CalendarAppearance {
            gap: 5,
            weekdays: WeekdaysPlacement::Outside,
        },
        collections: vec![CollectionAppearanceUpdate {
            profile: id,
            principal: Some(yandex_principal()),
            href: yandex_main(),
            visible: false,
            style: CalendarStyle::new([10, 20, 30], 7),
        }],
        google_collections: Vec::new(),
    };
    vault.set_appearance(&update).unwrap();
}

#[cfg(windows)]
fn lock_exclusively(path: &Path) -> File {
    use std::os::windows::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
fn write_protected(path: &Path, plaintext: &[u8]) {
    fs::write(path, super::dpapi::protect(plaintext).unwrap()).unwrap();
}

#[cfg(windows)]
fn read_protected(path: &Path) -> Vec<u8> {
    super::dpapi::unprotect(&fs::read(path).unwrap()).unwrap()
}

#[cfg(windows)]
fn open_err(path: &Path) -> VaultError {
    match CalendarVault::open(path, transport()) {
        Ok(_) => panic!("the tampered vault must be rejected"),
        Err(error) => error,
    }
}

#[cfg(windows)]
fn account_json<'a>(value: &'a mut serde_json::Value) -> &'a mut serde_json::Value {
    &mut value["google"]["accounts"][0]
}

#[cfg(windows)]
fn calendar_json<'a>(
    value: &'a mut serde_json::Value,
    id: &str,
) -> &'a mut serde_json::Value {
    value["google"]["accounts"][0]["calendars"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|calendar| calendar["id"] == id)
        .expect("calendar in envelope")
}

// ---- round trip, settings, styles, age -----------------------------------

#[cfg(windows)]
#[test]
fn google_account_settings_styles_and_snapshot_round_trip_through_one_dpapi_envelope() {
    let dir = TestDir::new("google-roundtrip");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let main = google_calendar_key(&key, CAL_MAIN);
    vault.google_set_calendar_visible(&main, false).unwrap();
    vault
        .google_set_calendar_style(&main, CalendarStyle::new([9, 8, 7], 6))
        .unwrap();
    vault.google_set_paused(&key, true).unwrap();
    vault.google_set_interval_minutes(&key, 17).unwrap();
    vault.google_set_last_full_success(&key, Some(now(100))).unwrap();

    let initial = vault.google_account(&key).unwrap();
    assert_eq!(initial.auth_state, GoogleAuthState::Active);
    assert_eq!(initial.client_id, google_client(CLIENT));
    assert_eq!(initial.account, key);
    assert_eq!(initial.interval_minutes, 17);
    assert!(initial.paused);
    assert_eq!(initial.last_full_success, Some(now(100)));
    assert_eq!(vault.google_bound_tokens(&key).unwrap(), token_a());
    let before = fs::read(&path).unwrap();
    for secret in [
        ACCESS_A,
        REFRESH_A,
        SECRET_TITLE,
        SECRET_LOCATION,
        SECRET_CALENDAR_NAME,
    ] {
        assert!(!contains_bytes(&before, secret.as_bytes()), "{secret}");
    }
    drop(vault);

    let reopened = CalendarVault::open(&path, transport()).unwrap();
    let account = reopened.google_account(&key).unwrap();
    assert_eq!(account.auth_state, GoogleAuthState::Active);
    assert_eq!(account.interval_minutes, 17);
    assert!(account.paused);
    assert_eq!(account.last_full_success, Some(now(100)));
    assert_eq!(reopened.google_bound_tokens(&key).unwrap(), token_a());
    assert_eq!(account.calendars.len(), 2);

    let calendar = account.calendar(&calendar_id(CAL_MAIN)).unwrap();
    assert!(calendar.selected);
    assert!(!calendar.visible);
    assert_eq!(calendar.style, CalendarStyle::new([9, 8, 7], 6));
    assert_eq!(calendar.display_name.as_deref(), Some(SECRET_CALENDAR_NAME));
    let snapshot = account
        .snapshot(&calendar_id(CAL_MAIN), &week_moscow())
        .unwrap();
    assert_eq!(snapshot.instances.len(), 2);
    assert_eq!(snapshot.instances[0].title, SECRET_TITLE);
    assert_eq!(snapshot.age(now(170)), Some(Duration::from_secs(60)));
    assert!(snapshot.age(now(100)).is_none());
    assert!(account.snapshot(&calendar_id(CAL_MAIN), &week_next()).is_none());
    assert!(account.snapshot(&calendar_id(CAL_MAIN), &week_berlin()).is_none());
    assert!(reopened
        .google_snapshot(&key, &calendar_id(CAL_WORK), &week_moscow())
        .is_some());
    assert_eq!(reopened.google_style(&google_calendar_key(&key, CAL_MAIN)), Some(CalendarStyle::new([9, 8, 7], 6)));

    let value: serde_json::Value = serde_json::from_slice(&read_protected(&path)).unwrap();
    assert_eq!(value["version"], serde_json::json!(VAULT_VERSION));
    assert_eq!(VAULT_VERSION, 3);
    assert!(value.get("google").is_some());
    assert_eq!(value["google"]["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(dir.names(), vec![VAULT_FILE_NAME.to_owned(), "calendar-vault.bin.lock".to_owned()]);
}

#[cfg(windows)]
#[test]
fn google_calendar_list_install_preserves_settings_and_validates_targets() {
    let dir = TestDir::new("google-install-list");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let main_key = google_calendar_key(&key, CAL_MAIN);
    vault.google_set_calendar_visible(&main_key, false).unwrap();
    vault
        .google_set_calendar_style(&main_key, CalendarStyle::new([1, 2, 3], 4))
        .unwrap();

    let mut changed = listed_calendar(CAL_MAIN, "renamed");
    changed.access_role = GoogleAccessRole::Writer;
    let count = vault
        .google_install_calendars(
            &key,
            vec![changed, listed_calendar(CAL_NEW, "new name")],
        )
        .unwrap();
    assert_eq!(count, 2);
    let account = vault.google_account(&key).unwrap();
    assert_eq!(account.calendars.len(), 2);
    let main = account.calendar(&calendar_id(CAL_MAIN)).unwrap();
    assert!(main.selected);
    assert!(!main.visible);
    assert_eq!(main.style, CalendarStyle::new([1, 2, 3], 4));
    assert_eq!(main.access_role, GoogleAccessRole::Writer);
    assert!(main.snapshot.is_some());
    let new = account.calendar(&calendar_id(CAL_NEW)).unwrap();
    assert!(!new.selected && new.visible);
    assert_eq!(new.style, CalendarStyle::default());
    assert!(new.snapshot.is_none());
    assert!(account.calendar(&calendar_id(CAL_WORK)).is_none());

    // Invalid settings are refused without a write.
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        vault.google_set_interval_minutes(&key, 0),
        Err(VaultError::InvalidInterval(0))
    ));
    assert!(matches!(
        vault.google_set_calendar_style(&main_key, CalendarStyle::new([0, 0, 0], 0)),
        Err(VaultError::GoogleInvalid(_))
    ));
    assert!(matches!(
        vault.google_set_calendar_selected(
            &GoogleCalendarKey::new(key.clone(), calendar_id("missing")),
            true
        ),
        Err(VaultError::UnknownGoogleCalendar)
    ));
    assert!(matches!(
        vault.google_set_paused(&account_key("missing"), true),
        Err(VaultError::UnknownGoogleAccount)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);

    // Deselecting clears this calendar's snapshot and unfinished flag.
    vault.google_set_calendar_selected(&main_key, false).unwrap();
    let account = vault.google_account(&key).unwrap();
    let main = account.calendar(&calendar_id(CAL_MAIN)).unwrap();
    assert!(!main.selected);
    assert!(main.snapshot.is_none());
    assert!(!main.unfinished);
    assert_eq!(main.style, CalendarStyle::new([1, 2, 3], 4));
    assert!(account.calendar(&calendar_id(CAL_NEW)).unwrap().visible);
}

// ---- mixed envelope / migrations ------------------------------------------

#[cfg(windows)]
#[test]
fn mixed_yandex_and_google_state_survive_restart_and_cross_writes() {
    let dir = TestDir::new("mixed");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (yandex_id, yandex_key) = seed_yandex(&mut vault);
    set_yandex_style(&mut vault, yandex_id);
    let google_key = seed_google_snapshots(&mut vault);
    drop(vault);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![yandex_key.clone()]);
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
    assert!(reopened
        .google_snapshot(&google_key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_some());
    assert_eq!(reopened.style_records().len(), 1);

    // A Yandex write keeps the complete Google branch.
    reopened.set_paused(&yandex_key, true).unwrap();
    assert!(reopened
        .google_snapshot(&google_key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_some());
    assert_eq!(reopened.google_account(&google_key).unwrap().calendars.len(), 2);
    assert_eq!(reopened.style_records().len(), 1);

    // A Google write keeps the Yandex store, settings and styles.
    reopened.google_set_paused(&google_key, true).unwrap();
    assert!(reopened.settings(&yandex_key).unwrap().paused);
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
    assert_eq!(reopened.style_records().len(), 1);
    drop(reopened);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.settings(&yandex_key).unwrap().paused);
    assert!(reopened.google_account(&google_key).unwrap().paused);
    assert_eq!(reopened.style_records().len(), 1);
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
    assert!(reopened
        .google_snapshot(&google_key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_some());

    // Local Google disconnect removes only that branch.
    reopened.google_disconnect(&google_key).unwrap();
    assert!(reopened.google_accounts().is_empty());
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
    assert_eq!(reopened.style_records().len(), 1);
    drop(reopened);

    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.google_accounts().is_empty());
    assert_eq!(reopened.profile_keys(), vec![yandex_key]);
    assert_eq!(reopened.style_records().len(), 1);
}

#[cfg(windows)]
#[test]
fn a_version_two_envelope_keeps_yandex_selection_and_styles_and_upgrades_only_on_write() {
    let dir = TestDir::new("v2-migration");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (yandex_id, yandex_key) = seed_yandex(&mut vault);
    set_yandex_style(&mut vault, yandex_id);
    let google_key = seed_google_snapshots(&mut vault);
    drop(vault);

    let mut value: serde_json::Value = serde_json::from_slice(&read_protected(&path)).unwrap();
    value["version"] = serde_json::json!(LEGACY_APPEARANCE_VAULT_VERSION);
    value.as_object_mut().unwrap().remove("google");
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.google_accounts().is_empty());
    assert_eq!(reopened.profile_keys(), vec![yandex_key.clone()]);
    assert_eq!(reopened.style_records().len(), 1);
    assert_eq!(reopened.style_records()[0].thickness, 7);
    assert_eq!(reopened.appearance().gap, 5);
    let collections = reopened.store().calendars(yandex_id).unwrap();
    assert!(collections[0].selected);
    assert!(!collections[0].visible);
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
    // Reading an old envelope never rewrites it.
    assert_eq!(fs::read(&path).unwrap(), before);

    reopened.google_connect(token_b()).unwrap();
    let after: serde_json::Value = serde_json::from_slice(&read_protected(&path)).unwrap();
    assert_eq!(after["version"], serde_json::json!(VAULT_VERSION));
    assert_eq!(after["google"]["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(after["appearance"]["gap"], serde_json::json!(5));
    assert_eq!(after["styles"].as_array().unwrap().len(), 1);
    assert!(reopened.store().calendars(yandex_id).unwrap()[0].selected);
    assert!(!reopened.store().calendars(yandex_id).unwrap()[0].visible);
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
    let _ = google_key;
}

#[cfg(windows)]
#[test]
fn a_version_one_envelope_loads_with_defaults_and_upgrades_only_on_write() {
    let dir = TestDir::new("v1-migration");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (yandex_id, yandex_key) = seed_yandex(&mut vault);
    set_yandex_style(&mut vault, yandex_id);
    drop(vault);

    let mut value: serde_json::Value = serde_json::from_slice(&read_protected(&path)).unwrap();
    value["version"] = serde_json::json!(LEGACY_VAULT_VERSION);
    value.as_object_mut().unwrap().remove("appearance");
    value.as_object_mut().unwrap().remove("styles");
    value.as_object_mut().unwrap().remove("google");
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.appearance(), CalendarAppearance::default());
    assert!(reopened.style_records().is_empty());
    assert!(reopened.google_accounts().is_empty());
    assert_eq!(reopened.profile_keys(), vec![yandex_key.clone()]);
    assert!(reopened.store().calendars(yandex_id).unwrap()[0].selected);
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
    assert_eq!(fs::read(&path).unwrap(), before);

    reopened.set_paused(&yandex_key, true).unwrap();
    let after: serde_json::Value = serde_json::from_slice(&read_protected(&path)).unwrap();
    assert_eq!(after["version"], serde_json::json!(VAULT_VERSION));
    assert_eq!(after["appearance"]["gap"], serde_json::json!(2));
    assert_eq!(after["appearance"]["weekdays"], serde_json::json!("inside"));
    assert_eq!(after["styles"].as_array().unwrap().len(), 0);
    assert_eq!(after["google"]["accounts"].as_array().unwrap().len(), 0);
    assert!(reopened.store().calendars(yandex_id).unwrap()[0].selected);
    assert!(reopened
        .store()
        .snapshot(yandex_id, &yandex_main(), &week_moscow())
        .is_some());
}

// ---- token rotation --------------------------------------------------------

#[cfg(windows)]
#[test]
fn token_rotation_marker_is_durable_and_blocks_the_old_token_after_restart() {
    let dir = TestDir::new("google-rotation");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let (ticket, old) = vault.begin_google_token_refresh(&key).unwrap();
    assert_eq!(old, token_a());
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::RotationPending);
    assert!(vault.google_bound_tokens(&key).is_none());
    assert!(matches!(
        vault.begin_google_token_refresh(&key),
        Err(VaultError::GoogleLoginRequired)
    ));
    drop(ticket);
    drop(vault);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(
        reopened.google_account(&key).unwrap().auth_state,
        GoogleAuthState::RotationPending
    );
    assert!(reopened.google_bound_tokens(&key).is_none());
    // The rotation marker is not a calendar-load marker: snapshots survive.
    assert!(reopened
        .google_snapshot(&key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_some());
    assert!(!reopened
        .google_account(&key)
        .unwrap()
        .calendar(&calendar_id(CAL_MAIN))
        .unwrap()
        .unfinished);
    assert!(matches!(
        reopened.begin_google_token_refresh(&key),
        Err(VaultError::GoogleLoginRequired)
    ));

    // A new verified sign-in replaces the tokens and clears the marker.
    reopened.google_connect(token_a2()).unwrap();
    assert_eq!(reopened.google_account(&key).unwrap().auth_state, GoogleAuthState::Active);
    assert_eq!(reopened.google_bound_tokens(&key).unwrap(), token_a2());

    // ResultLost keeps RotationPending without storing a new token.
    let (ticket, _) = reopened.begin_google_token_refresh(&key).unwrap();
    reopened
        .complete_google_token_refresh(ticket, GoogleTokenRefreshOutcome::ResultLost)
        .unwrap();
    assert_eq!(reopened.google_account(&key).unwrap().auth_state, GoogleAuthState::RotationPending);
    assert!(reopened.google_bound_tokens(&key).is_none());
    drop(reopened);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.google_account(&key).unwrap().auth_state, GoogleAuthState::RotationPending);
    assert!(reopened.google_bound_tokens(&key).is_none());
    assert!(matches!(
        reopened.begin_google_token_refresh(&key),
        Err(VaultError::GoogleLoginRequired)
    ));
}

#[cfg(windows)]
#[test]
fn token_refresh_outcomes_preserve_temporary_failure_and_require_login_on_reauth() {
    let dir = TestDir::new("google-outcomes");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);

    // Proven temporary failure without rotation: old tokens stay active.
    let (ticket, old) = vault.begin_google_token_refresh(&key).unwrap();
    vault
        .complete_google_token_refresh(ticket, GoogleTokenRefreshOutcome::TemporaryFailure)
        .unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::Active);
    assert_eq!(vault.google_bound_tokens(&key).unwrap(), old);
    drop(vault);
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::Active);
    assert_eq!(vault.google_bound_tokens(&key).unwrap(), token_a());

    // Successful rotation replaces both tokens.
    let fresh = token_a2();
    let (ticket, _) = vault.begin_google_token_refresh(&key).unwrap();
    vault
        .complete_google_token_refresh(ticket, GoogleTokenRefreshOutcome::Refreshed(fresh.clone()))
        .unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::Active);
    assert_eq!(vault.google_bound_tokens(&key).unwrap(), fresh);
    drop(vault);
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(vault.google_bound_tokens(&key).unwrap(), fresh);

    // Wrong account binding is refused and no new token is stored.
    let (ticket, _) = vault.begin_google_token_refresh(&key).unwrap();
    let wrong_sub = token_b();
    assert!(matches!(
        vault.complete_google_token_refresh(
            ticket,
            GoogleTokenRefreshOutcome::Refreshed(wrong_sub)
        ),
        Err(VaultError::GoogleTokenBinding)
    ));
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::RotationPending);
    assert!(vault.google_bound_tokens(&key).is_none());
    vault.google_connect(fresh.clone()).unwrap();

    // Same sub, a different client id: also refused.
    let (ticket, _) = vault.begin_google_token_refresh(&key).unwrap();
    let wrong_client = bound_tokens(SUB_A, OTHER_CLIENT, ACCESS_2, Some(REFRESH_2), now(400));
    assert!(matches!(
        vault.complete_google_token_refresh(
            ticket,
            GoogleTokenRefreshOutcome::Refreshed(wrong_client)
        ),
        Err(VaultError::GoogleTokenBinding)
    ));
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::RotationPending);
    vault.google_connect(fresh.clone()).unwrap();

    // A new token write that cannot be persisted is never published.
    let (ticket, _) = vault.begin_google_token_refresh(&key).unwrap();
    let newer = bound_tokens(SUB_A, CLIENT, "fake-access-token-A3-SECRET", Some("fake-refresh-A3-SECRET"), now(500));
    let lock = lock_exclusively(&path);
    assert!(matches!(
        vault.complete_google_token_refresh(
            ticket,
            GoogleTokenRefreshOutcome::Refreshed(newer.clone())
        ),
        Err(VaultError::Io { .. })
    ));
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::RotationPending);
    assert!(vault.google_bound_tokens(&key).is_none());
    drop(lock);
    drop(vault);
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::RotationPending);
    assert!(vault.google_bound_tokens(&key).is_none());
    vault.google_connect(newer).unwrap();

    // invalid_grant branch: LoginRequired, tokens gone, snapshots hidden.
    let (ticket, _) = vault.begin_google_token_refresh(&key).unwrap();
    vault
        .complete_google_token_refresh(ticket, GoogleTokenRefreshOutcome::ReauthRequired)
        .unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::LoginRequired);
    assert!(vault.google_bound_tokens(&key).is_none());
    assert!(vault
        .google_snapshot(&key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_none());
    drop(vault);
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::LoginRequired);
    assert!(vault.google_bound_tokens(&key).is_none());
    assert!(vault
        .google_snapshot(&key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_none());
    vault.google_connect(token_a2()).unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::Active);
    assert!(vault
        .google_snapshot(&key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_none());
    assert!(vault.google_bound_tokens(&key).is_some());

    // Second 401 / invalid_grant outside a ticket also requires sign-in.
    load_ok(
        &mut vault,
        &key,
        CAL_MAIN,
        &week_moscow(),
        vec![timed_instance("event-1", SECRET_TITLE, week_start_seconds(&week_moscow()))],
        now(600),
    );
    vault.google_mark_login_required(&key).unwrap();
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::LoginRequired);
    assert!(vault.google_bound_tokens(&key).is_none());
    assert!(vault
        .google_snapshot(&key, &calendar_id(CAL_MAIN), &week_moscow())
        .is_none());
}

// ---- calendar load unfinished / snapshots ----------------------------------

#[cfg(windows)]
#[test]
fn unfinished_calendar_load_drops_only_its_own_snapshot_after_restart() {
    let dir = TestDir::new("google-unfinished");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let main = calendar_id(CAL_MAIN);
    let work = calendar_id(CAL_WORK);
    let ticket = vault
        .begin_google_calendar_refresh(&key, &main, &week_moscow())
        .unwrap();
    assert!(vault.google_account(&key).unwrap().calendar(&main).unwrap().unfinished);
    drop(ticket);
    drop(vault);

    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.google_snapshot(&key, &main, &week_moscow()).is_none());
    assert!(reopened.google_snapshot(&key, &work, &week_moscow()).is_some());
    assert_eq!(reopened.google_account(&key).unwrap().auth_state, GoogleAuthState::Active);
    assert!(reopened.google_account(&key).unwrap().calendar(&main).unwrap().unfinished);
    assert!(!reopened.google_account(&key).unwrap().calendar(&work).unwrap().unfinished);
    drop(reopened);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    let base = week_start_seconds(&week_moscow());
    load_ok(
        &mut reopened,
        &key,
        CAL_MAIN,
        &week_moscow(),
        vec![timed_instance("event-1", SECRET_TITLE, base)],
        now(210),
    );
    assert_eq!(
        reopened.google_snapshot(&key, &main, &week_moscow()).unwrap().instances.len(),
        1
    );
    assert!(!reopened.google_account(&key).unwrap().calendar(&main).unwrap().unfinished);
    assert!(reopened.google_snapshot(&key, &work, &week_moscow()).is_some());
}

#[cfg(windows)]
#[test]
fn calendar_failures_keep_the_old_snapshot_except_confirmed_loss_and_empty_success_clears_events() {
    let dir = TestDir::new("google-calendar-outcomes");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let main = calendar_id(CAL_MAIN);
    let work = calendar_id(CAL_WORK);

    // A transient failure keeps the old snapshot and clears the marker.
    let ticket = vault
        .begin_google_calendar_refresh(&key, &main, &week_moscow())
        .unwrap();
    let completion = vault
        .complete_google_calendar_refresh(
            ticket,
            Err(GoogleCalendarError::RateLimited { retry_after: None }),
            now(200),
        )
        .unwrap();
    assert!(matches!(completion, GoogleCalendarCompletion::Failed { .. }));
    assert_eq!(vault.google_snapshot(&key, &main, &week_moscow()).unwrap().instances.len(), 2);
    assert!(!vault.google_account(&key).unwrap().calendar(&main).unwrap().unfinished);

    // Confirmed access loss hides only that calendar's data.
    let ticket = vault
        .begin_google_calendar_refresh(&key, &main, &week_moscow())
        .unwrap();
    let completion = vault
        .complete_google_calendar_refresh(
            ticket,
            Err(GoogleCalendarError::AccessLost),
            now(210),
        )
        .unwrap();
    assert_eq!(
        completion,
        GoogleCalendarCompletion::Failed { error: GoogleCalendarError::AccessLost }
    );
    assert!(vault.google_snapshot(&key, &main, &week_moscow()).is_none());
    assert!(vault.google_snapshot(&key, &work, &week_moscow()).is_some());
    assert!(vault.google_account(&key).unwrap().calendar(&main).unwrap().selected);

    // NotFound also confirms the calendar data is gone.
    load_ok(
        &mut vault,
        &key,
        CAL_MAIN,
        &week_moscow(),
        vec![timed_instance("event-1", SECRET_TITLE, week_start_seconds(&week_moscow()))],
        now(220),
    );
    let ticket = vault
        .begin_google_calendar_refresh(&key, &main, &week_moscow())
        .unwrap();
    vault
        .complete_google_calendar_refresh(ticket, Err(GoogleCalendarError::NotFound), now(230))
        .unwrap();
    assert!(vault.google_snapshot(&key, &main, &week_moscow()).is_none());

    // Stale ticket after a selection change changes nothing.
    let ticket = vault
        .begin_google_calendar_refresh(&key, &work, &week_moscow())
        .unwrap();
    vault
        .google_set_calendar_selected(&google_calendar_key(&key, CAL_WORK), false)
        .unwrap();
    assert!(matches!(
        vault.complete_google_calendar_refresh(ticket, Ok(vec![]), now(240)),
        Err(VaultError::GoogleStaleTicket)
    ));
    assert!(vault.google_snapshot(&key, &work, &week_moscow()).is_none());

    // Successful empty list is a stored empty snapshot, not "no answer".
    vault
        .google_set_calendar_selected(&google_calendar_key(&key, CAL_WORK), true)
        .unwrap();
    let completion = load_ok(&mut vault, &key, CAL_WORK, &week_moscow(), vec![], now(250));
    assert_eq!(completion, GoogleCalendarCompletion::Stored { events: 0 });
    let snapshot = vault.google_snapshot(&key, &work, &week_moscow()).unwrap();
    assert!(snapshot.instances.is_empty());
    assert_eq!(snapshot.fetched_at, now(250));
    assert_eq!(snapshot.age(now(310)), Some(Duration::from_secs(60)));

    // An error outcome cannot resurrect a snapshot after a restart.
    let before = vault.google_snapshot(&key, &work, &week_moscow()).unwrap().instances.len();
    assert_eq!(before, 0);
}

#[cfg(windows)]
#[test]
fn a_successful_calendar_result_write_failure_is_not_published_or_recovered_as_success() {
    let dir = TestDir::new("google-calendar-writefail");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let main = calendar_id(CAL_MAIN);
    let ticket = vault
        .begin_google_calendar_refresh(&key, &main, &week_moscow())
        .unwrap();
    let lock = lock_exclusively(&path);
    let replacement = vec![timed_instance("event-new", SECRET_TITLE, week_start_seconds(&week_moscow()))];
    assert!(matches!(
        vault.complete_google_calendar_refresh(ticket, Ok(replacement), now(400)),
        Err(VaultError::Io { .. })
    ));
    let account = vault.google_account(&key).unwrap();
    assert!(account.calendar(&main).unwrap().unfinished);
    assert_eq!(account.calendar(&main).unwrap().snapshot.as_ref().unwrap().instances.len(), 2);
    drop(lock);
    drop(vault);

    // Restart after a failed write: the unfinished calendar's old snapshot
    // is dropped, it can no longer be presented as a completed load.
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.google_snapshot(&key, &main, &week_moscow()).is_none());
    assert!(reopened.google_snapshot(&key, &calendar_id(CAL_WORK), &week_moscow()).is_some());
    let ticket = reopened
        .begin_google_calendar_refresh(&key, &main, &week_moscow())
        .unwrap();
    let completion = reopened
        .complete_google_calendar_refresh(
            ticket,
            Ok(vec![timed_instance("event-new", SECRET_TITLE, week_start_seconds(&week_moscow()))]),
            now(410),
        )
        .unwrap();
    assert_eq!(completion, GoogleCalendarCompletion::Stored { events: 1 });
    let snapshot = reopened.google_snapshot(&key, &main, &week_moscow()).unwrap();
    assert_eq!(snapshot.instances.len(), 1);
    assert_eq!(snapshot.instances[0].event_id.as_str(), "event-new");
}

// ---- snapshots keyed by zone and boundaries -------------------------------

#[cfg(windows)]
#[test]
fn snapshots_are_bound_to_the_week_zone_and_utc_boundaries() {
    let dir = TestDir::new("google-week-key");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google(&mut vault);
    let main = calendar_id(CAL_MAIN);

    load_ok(
        &mut vault,
        &key,
        CAL_MAIN,
        &week_moscow(),
        vec![timed_instance("event-1", SECRET_TITLE, week_start_seconds(&week_moscow()))],
        now(100),
    );
    assert!(vault.google_snapshot(&key, &main, &week_moscow()).is_some());
    assert!(vault.google_snapshot(&key, &main, &week_next()).is_none());
    assert!(vault.google_snapshot(&key, &main, &week_berlin()).is_none());

    load_ok(
        &mut vault,
        &key,
        CAL_MAIN,
        &week_berlin(),
        vec![timed_instance("event-2", SECRET_TITLE_2, week_start_seconds(&week_berlin()))],
        now(200),
    );
    assert!(vault.google_snapshot(&key, &main, &week_moscow()).is_none());
    let snapshot = vault.google_snapshot(&key, &main, &week_berlin()).unwrap();
    assert_eq!(snapshot.week, week_berlin());
    assert_eq!(snapshot.week.timezone().name(), "Europe/Berlin");
    assert_eq!(snapshot.week.start_utc(), week_berlin().start_utc());
    assert_eq!(snapshot.week.end_utc(), week_berlin().end_utc());
    assert_eq!(snapshot.instances[0].event_id.as_str(), "event-2");

    let value: serde_json::Value = serde_json::from_slice(&read_protected(&path)).unwrap();
    let week_json = &value["google"]["accounts"][0]["calendars"]
        .as_array()
        .unwrap()
        .iter()
        .find(|calendar| calendar["id"] == CAL_MAIN)
        .unwrap()["snapshot"]["week"];
    assert_eq!(week_json["timezone"], "Europe/Berlin");
    assert_eq!(week_json["monday"], "2026-12-28");
    assert_eq!(week_json["start_utc"].as_i64().unwrap(), week_berlin().start_utc().timestamp());
    assert_eq!(week_json["end_utc"].as_i64().unwrap(), week_berlin().end_utc().timestamp());
}

// ---- integrity, uniqueness, tamper rejection ------------------------------

#[cfg(windows)]
#[test]
fn tampered_google_state_is_rejected_without_rewrite_or_detail_leak() {
    let dir = TestDir::new("google-tamper");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    drop(vault);
    let original: serde_json::Value =
        serde_json::from_slice(&read_protected(&path)).unwrap();
    assert_eq!(original["version"], serde_json::json!(VAULT_VERSION));

    let mut cases: Vec<(&'static str, serde_json::Value)> = Vec::new();

    let mut value = original.clone();
    let duplicate = account_json(&mut value).clone();
    value["google"]["accounts"].as_array_mut().unwrap().push(duplicate);
    cases.push(("duplicate google account", value));

    let mut value = original.clone();
    let duplicate = calendar_json(&mut value, CAL_MAIN).clone();
    account_json(&mut value)["calendars"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    cases.push(("duplicate google calendar", value));

    let mut value = original.clone();
    {
        let snapshot = &mut calendar_json(&mut value, CAL_MAIN)["snapshot"];
        let events = snapshot["instances"].as_array_mut().unwrap();
        let duplicate = events[0].clone();
        events.push(duplicate);
    }
    cases.push(("duplicate google event", value));

    let mut value = original.clone();
    let main_snapshot = calendar_json(&mut value, CAL_MAIN)["snapshot"].clone();
    calendar_json(&mut value, CAL_WORK)["snapshot"] = main_snapshot;
    cases.push(("google snapshot owner", value));

    let mut value = original.clone();
    calendar_json(&mut value, CAL_MAIN)["snapshot"]["sub"] = serde_json::json!(SUB_B);
    cases.push(("google snapshot owner", value));

    let mut value = original.clone();
    calendar_json(&mut value, CAL_MAIN)["selected"] = serde_json::json!(false);
    cases.push(("google snapshot state", value));

    let mut value = original.clone();
    calendar_json(&mut value, CAL_MAIN)["access_role"] = serde_json::json!("freeBusyReader");
    cases.push(("google snapshot state", value));

    let mut value = original.clone();
    calendar_json(&mut value, CAL_MAIN)["deleted"] = serde_json::json!(true);
    cases.push(("google snapshot state", value));

    let mut value = original.clone();
    account_json(&mut value)["auth_state"] = serde_json::json!("login_required");
    account_json(&mut value)["tokens"] = serde_json::Value::Null;
    cases.push(("google snapshot state", value));

    let mut value = original.clone();
    account_json(&mut value)["deleting"] = serde_json::json!(true);
    cases.push(("google snapshot state", value));

    let mut value = original.clone();
    account_json(&mut value)["tokens"]["access_token"] = serde_json::json!("");
    cases.push(("google token", value));

    let mut value = original.clone();
    account_json(&mut value)["client_id"] = serde_json::json!("another-client");
    cases.push(("google token binding", value));

    let mut value = original.clone();
    account_json(&mut value)["interval_minutes"] = serde_json::json!(0);
    cases.push(("google interval", value));

    let mut value = original.clone();
    calendar_json(&mut value, CAL_MAIN)["style"]["thickness"] = serde_json::json!(0);
    cases.push(("google calendar style", value));

    let mut value = original.clone();
    let start = calendar_json(&mut value, CAL_MAIN)["snapshot"]["week"]["start_utc"]
        .as_i64()
        .unwrap();
    calendar_json(&mut value, CAL_MAIN)["snapshot"]["week"]["start_utc"] =
        serde_json::json!(start + 1);
    cases.push(("google snapshot week", value));

    let mut value = original.clone();
    calendar_json(&mut value, CAL_MAIN)["snapshot"]["week"]["timezone"] =
        serde_json::json!("No/Such_Zone");
    cases.push(("google snapshot week", value));

    let mut value = original.clone();
    account_json(&mut value)["auth_state"] = serde_json::json!("login_required");
    cases.push(("google auth state", value));

    let mut value = original.clone();
    calendar_json(&mut value, CAL_MAIN)["id"] = serde_json::json!("");
    cases.push(("google calendar id", value));

    let mut value = original.clone();
    account_json(&mut value)["sub"] = serde_json::json!("");
    cases.push(("google account", value));

    let mut value = original.clone();
    {
        let time = &mut calendar_json(&mut value, CAL_MAIN)["snapshot"]["instances"][0]["time"];
        // The first snapshotted event is a timed UTC instance.
        let start = time["start_seconds"].as_i64().unwrap();
        time["end_seconds"] = serde_json::json!(start - 1);
        time["end_nanos"] = serde_json::json!(0);
    }
    cases.push(("google event time", value));

    for (label, value) in cases {
        write_protected(&path, &serde_json::to_vec(&value).unwrap());
        let before = fs::read(&path).unwrap();
        let error = open_err(&path);
        match &error {
            VaultError::Envelope(actual) => assert_eq!(*actual, label),
            other => panic!("expected Envelope({label}), got {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), before, "{label} was rewritten");
        let text = format!("{error:?}");
        for secret in [
            ACCESS_A,
            REFRESH_A,
            SECRET_TITLE,
            SECRET_LOCATION,
            SECRET_CALENDAR_NAME,
            SUB_A,
        ] {
            assert!(!text.contains(secret), "{label}: {secret} leaked in debug");
        }
    }
    // The untouched envelope still opens with the same semantics.
    write_protected(&path, &serde_json::to_vec(&original).unwrap());
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.google_snapshot(&key, &calendar_id(CAL_MAIN), &week_moscow()).is_some());
}

#[cfg(windows)]
#[test]
fn version_three_requires_google_and_accounts_and_legacy_cannot_carry_google_data() {
    let dir = TestDir::new("google-v3-fields");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    vault.google_connect(token_a()).unwrap();
    drop(vault);
    let original: serde_json::Value = serde_json::from_slice(&read_protected(&path)).unwrap();
    assert_eq!(original["version"], serde_json::json!(VAULT_VERSION));

    let mut value = original.clone();
    value.as_object_mut().unwrap().remove("google");
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();
    match open_err(&path) {
        VaultError::Envelope("missing google branch") => {}
        other => panic!("missing google branch must be rejected: {other:?}"),
    }
    assert_eq!(fs::read(&path).unwrap(), before);

    let mut value = original.clone();
    value["google"].as_object_mut().unwrap().remove("accounts");
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();
    match open_err(&path) {
        VaultError::Envelope("malformed envelope") => {}
        other => panic!("missing google.accounts must be rejected: {other:?}"),
    }
    assert_eq!(fs::read(&path).unwrap(), before);

    // A non-empty Google branch in an old version is damaged data too.
    let mut value = original.clone();
    value["version"] = serde_json::json!(LEGACY_APPEARANCE_VAULT_VERSION);
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();
    match open_err(&path) {
        VaultError::Envelope("google branch in legacy envelope") => {}
        other => panic!("legacy Google data must be rejected: {other:?}"),
    }
    assert_eq!(fs::read(&path).unwrap(), before);

    // Compatibility: v1/v2 may omit the branch or keep an explicitly empty
    // one (they were accepted by the pre-Google reader and old tests).
    for version in [LEGACY_VAULT_VERSION, LEGACY_APPEARANCE_VAULT_VERSION] {
        for google in [None, Some(serde_json::json!({"accounts": []}))] {
            let mut value = original.clone();
            value["version"] = serde_json::json!(version);
            match google.clone() {
                Some(empty) => {
                    value["google"] = empty;
                }
                None => {
                    value.as_object_mut().unwrap().remove("google");
                }
            }
            // These minimal v2/v1 shapes predate appearance/styles; strip
            // them for v1 exactly like the old compatibility test does.
            if version == LEGACY_VAULT_VERSION {
                value.as_object_mut().unwrap().remove("appearance");
                value.as_object_mut().unwrap().remove("styles");
            }
            write_protected(&path, &serde_json::to_vec(&value).unwrap());
            let before = fs::read(&path).unwrap();
            let reopened = CalendarVault::open(&path, transport()).unwrap();
            assert!(reopened.google_accounts().is_empty());
            assert_eq!(fs::read(&path).unwrap(), before, "a legacy read must not rewrite");
            drop(reopened);
        }
    }
}

#[cfg(windows)]
#[test]
fn a_failed_calendar_list_write_hides_unavailable_snapshots_in_memory_only() {
    let dir = TestDir::new("google-list-writefail");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let before = fs::read(&path).unwrap();

    let mut downgraded = listed_calendar(CAL_MAIN, "renamed");
    downgraded.access_role = GoogleAccessRole::FreeBusyReader;
    let lock = lock_exclusively(&path);
    // First only CAL_WORK disappears: the still-readable main calendar keeps
    // its snapshot, while the missing one is hidden at once.
    assert!(matches!(
        vault.google_install_calendars(&key, vec![listed_calendar(CAL_MAIN, "renamed")]),
        Err(VaultError::Io { .. })
    ));
    let account = vault.google_account(&key).unwrap();
    assert_eq!(account.calendars.len(), 2);
    assert_eq!(
        account.calendar(&calendar_id(CAL_MAIN)).unwrap().display_name.as_deref(),
        Some(SECRET_CALENDAR_NAME)
    );
    assert!(account.calendar(&calendar_id(CAL_MAIN)).unwrap().snapshot.is_some());
    assert!(account.calendar(&calendar_id(CAL_WORK)).unwrap().snapshot.is_none());
    // Now a confirmed downgrade of CAL_MAIN as well: its snapshot is hidden
    // in memory too and no list field is confirmed.
    assert!(matches!(
        vault.google_install_calendars(&key, vec![downgraded]),
        Err(VaultError::Io { .. })
    ));
    // The incoming list (rename, downgrade, removal of CAL_WORK) is NOT
    // confirmed: the old list metadata and count stay intact.
    let account = vault.google_account(&key).unwrap();
    assert_eq!(account.calendars.len(), 2);
    let main = account.calendar(&calendar_id(CAL_MAIN)).unwrap();
    assert_eq!(main.access_role, GoogleAccessRole::Owner);
    assert_eq!(main.display_name.as_deref(), Some(SECRET_CALENDAR_NAME));
    assert!(account.calendar(&calendar_id(CAL_WORK)).is_some());
    // But both snapshots made unavailable by the confirmed addition are
    // hidden immediately in memory.
    assert!(main.snapshot.is_none());
    assert!(account.calendar(&calendar_id(CAL_WORK)).unwrap().snapshot.is_none());
    assert!(!main.unfinished);
    drop(lock);

    // Both attempts to write failed while locked, so the file still holds the
    // old snapshots: that is the restart limitation until persist/retry works.
    assert_eq!(fs::read(&path).unwrap(), before);
    vault.persist().unwrap();
    drop(vault);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    let account = reopened.google_account(&key).unwrap();
    assert_eq!(account.calendars.len(), 2);
    assert!(account.calendar(&calendar_id(CAL_MAIN)).unwrap().snapshot.is_none());
    assert!(account.calendar(&calendar_id(CAL_WORK)).unwrap().snapshot.is_none());
    assert_eq!(account.calendar(&calendar_id(CAL_MAIN)).unwrap().access_role, GoogleAccessRole::Owner);

    // Retrying the same incoming list succeeds and only then is it confirmed.
    let mut downgraded = listed_calendar(CAL_MAIN, "renamed");
    downgraded.access_role = GoogleAccessRole::FreeBusyReader;
    assert_eq!(reopened.google_install_calendars(&key, vec![downgraded]).unwrap(), 1);
    let account = reopened.google_account(&key).unwrap();
    assert_eq!(account.calendars.len(), 1);
    let main = account.calendar(&calendar_id(CAL_MAIN)).unwrap();
    assert_eq!(main.access_role, GoogleAccessRole::FreeBusyReader);
    assert!(main.snapshot.is_none());
}

// ---- failure, tombstone, local disconnect ---------------------------------

#[cfg(windows)]
#[test]
fn failed_google_writes_are_not_confirmed_and_tombstones_retry_after_restart() {
    let dir = TestDir::new("google-write-fail");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let before = fs::read(&path).unwrap();

    let lock = lock_exclusively(&path);
    assert!(matches!(
        vault.google_set_paused(&key, true),
        Err(VaultError::Io { .. })
    ));
    assert!(!vault.google_account(&key).unwrap().paused);

    assert!(matches!(
        vault.google_connect(token_b()),
        Err(VaultError::Io { .. })
    ));
    assert!(vault.google_account(&account_key(SUB_B)).is_none());

    assert!(matches!(
        vault.begin_google_token_refresh(&key),
        Err(VaultError::Io { .. })
    ));
    assert_eq!(vault.google_account(&key).unwrap().auth_state, GoogleAuthState::Active);

    // The tombstone is applied in memory immediately when its write fails:
    // the account is hidden and not confirmed deleted.
    assert!(matches!(
        vault.google_disconnect(&key),
        Err(VaultError::Io { .. })
    ));
    assert!(vault.google_account(&key).unwrap().deleting);
    assert!(vault.google_bound_tokens(&key).is_none());
    assert!(vault.google_snapshot(&key, &calendar_id(CAL_MAIN), &week_moscow()).is_none());
    assert_eq!(vault.google_pending_deletions(), vec![key.clone()]);
    drop(lock);
    // None of the failed writes replaced the old ciphertext.
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(
        dir.names(),
        vec![VAULT_FILE_NAME.to_owned(), "calendar-vault.bin.lock".to_owned()]
    );

    // Persist the already-applied tombstone, then reopen: the pending
    // deletion survives a restart and is completed only by its retry.
    vault.persist().unwrap();
    drop(vault);
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.google_pending_deletions(), vec![key.clone()]);
    assert!(reopened.google_account(&key).unwrap().deleting);
    assert!(reopened.google_bound_tokens(&key).is_none());
    assert!(matches!(
        reopened.google_connect(token_a()),
        Err(VaultError::GoogleDeletionPending)
    ));
    reopened.google_retry_disconnect(&key).unwrap();
    assert!(reopened.google_account(&key).is_none());
    assert!(reopened.google_pending_deletions().is_empty());
    assert!(matches!(
        reopened.google_retry_disconnect(&key),
        Err(VaultError::UnknownGoogleAccount)
    ));
    drop(reopened);
    assert!(CalendarVault::open(&path, transport()).unwrap().google_accounts().is_empty());
}

#[cfg(windows)]
#[test]
fn google_disconnect_removes_only_the_chosen_account_and_never_reaches_the_network() {
    let dir = TestDir::new("google-disconnect");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (yandex_id, yandex_key) = seed_yandex(&mut vault);
    let key_a = seed_google_snapshots(&mut vault);
    let key_b = vault.google_connect(token_b()).unwrap();
    vault
        .google_install_calendars(&key_b, vec![listed_calendar(CAL_NEW, "B calendar")])
        .unwrap();
    let main_b = google_calendar_key(&key_b, CAL_NEW);
    vault.google_set_calendar_selected(&main_b, true).unwrap();
    let _ = load_ok(
        &mut vault,
        &key_b,
        CAL_NEW,
        &week_moscow(),
        vec![timed_instance("event-b", "SECRET-B-TITLE", week_start_seconds(&week_moscow()))],
        now(130),
    );

    vault.google_disconnect(&key_a).unwrap();
    assert!(vault.google_account(&key_a).is_none());
    assert!(vault.google_account(&key_b).is_some());
    assert!(vault.google_snapshot(&key_b, &calendar_id(CAL_NEW), &week_moscow()).is_some());
    assert_eq!(vault.google_account(&key_b).unwrap().calendars.len(), 1);
    assert!(vault.store().snapshot(yandex_id, &yandex_main(), &week_moscow()).is_some());
    assert_eq!(vault.profile_keys(), vec![yandex_key.clone()]);
    assert!(matches!(
        vault.google_retry_disconnect(&key_b),
        Err(VaultError::GoogleNotDeleting)
    ));
    drop(vault);

    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.google_accounts().len(), 1);
    assert!(reopened.google_account(&key_b).is_some());
    assert!(reopened.google_snapshot(&key_b, &calendar_id(CAL_NEW), &week_moscow()).is_some());
    assert!(reopened.store().snapshot(yandex_id, &yandex_main(), &week_moscow()).is_some());
}

// ---- Debug / export leaks --------------------------------------------------

#[cfg(windows)]
#[test]
fn debug_and_yandex_export_never_contain_google_tokens_or_event_text() {
    let dir = TestDir::new("google-debug");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (yandex_id, _) = seed_yandex(&mut vault);
    let key = seed_google_snapshots(&mut vault);
    let main = calendar_id(CAL_MAIN);

    let account = vault.google_account(&key).unwrap();
    let calendar = account.calendar(&main).unwrap();
    let snapshot = account.snapshot(&main, &week_moscow()).unwrap();
    let mut texts = vec![
        format!("{account:?}"),
        format!("{calendar:?}"),
        format!("{snapshot:?}"),
        format!("{:?}", vault.google_accounts()),
        format!("{bound_tokens:?}", bound_tokens = token_a()),
        format!("{:?}", VaultError::GoogleInvalid("google token")),
        format!("{}", VaultError::GoogleInvalid("google token")),
    ];

    let calendar_ticket = vault
        .begin_google_calendar_refresh(&key, &main, &week_moscow())
        .unwrap();
    texts.push(format!("{calendar_ticket:?}"));
    let (token_ticket, bound) = vault.begin_google_token_refresh(&key).unwrap();
    texts.push(format!("{token_ticket:?}"));
    texts.push(format!("{bound:?}"));
    drop(calendar_ticket);
    drop(token_ticket);

    let secrets = [
        ACCESS_A,
        REFRESH_A,
        SECRET_TITLE,
        SECRET_TITLE_2,
        SECRET_LOCATION,
        SECRET_CALENDAR_NAME,
        SECRET_YANDEX_TITLE,
        SUB_A,
        CAL_MAIN,
    ];
    for text in &texts {
        for secret in secrets {
            assert!(!text.contains(secret), "Debug leaked {secret}: {text}");
        }
    }
    let export = vault.store().export_state().to_bytes();
    for secret in [ACCESS_A, REFRESH_A, SECRET_TITLE, SECRET_LOCATION, SECRET_CALENDAR_NAME] {
        assert!(!contains_bytes(&export, secret.as_bytes()), "export leaked {secret}");
    }
    assert!(contains_bytes(&export, b"yandex"));
    let _ = yandex_id;

    // The raw encrypted vault does not expose any plaintext either.
    let raw = fs::read(&path).unwrap();
    for secret in [ACCESS_A, REFRESH_A, SECRET_TITLE, SECRET_LOCATION] {
        assert!(!contains_bytes(&raw, secret.as_bytes()), "ciphertext leaked {secret}");
    }
}

#[cfg(windows)]
#[test]
fn google_relogin_same_sub_updates_tokens_without_duplicate_and_keeps_local_state() {
    let dir = TestDir::new("google-relogin");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let key = seed_google_snapshots(&mut vault);
    let main = google_calendar_key(&key, CAL_MAIN);
    vault.google_set_paused(&key, true).unwrap();
    vault.google_set_interval_minutes(&key, 9).unwrap();
    vault.google_set_calendar_style(&main, CalendarStyle::new([7, 7, 7], 5)).unwrap();

    let newer = bound_tokens(SUB_A, OTHER_CLIENT, ACCESS_2, Some(REFRESH_2), now(999));
    let again = vault.google_connect(newer.clone()).unwrap();
    assert_eq!(again, key);
    assert_eq!(vault.google_accounts().len(), 1);
    let account = vault.google_account(&key).unwrap();
    assert_eq!(account.auth_state, GoogleAuthState::Active);
    assert_eq!(account.client_id, google_client(OTHER_CLIENT));
    assert!(account.paused);
    assert_eq!(account.interval_minutes, 9);
    assert_eq!(vault.google_bound_tokens(&key).unwrap(), newer);
    assert_eq!(account.calendar(&calendar_id(CAL_MAIN)).unwrap().style, CalendarStyle::new([7, 7, 7], 5));
    assert!(account.snapshot(&calendar_id(CAL_MAIN), &week_moscow()).is_some());
    drop(vault);

    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(vault.google_accounts().len(), 1);
    assert_eq!(vault.google_bound_tokens(&key).unwrap(), newer);
    assert!(vault.google_account(&key).unwrap().paused);

    // A confirmed calendarList downgrade to freeBusyReader hides the copy
    // while keeping the account, selection and style.
    let mut downgraded = listed_calendar(CAL_MAIN, "main");
    downgraded.access_role = GoogleAccessRole::FreeBusyReader;
    vault.google_install_calendars(&key, vec![downgraded]).unwrap();
    let account = vault.google_account(&key).unwrap();
    let main_state = account.calendar(&calendar_id(CAL_MAIN)).unwrap();
    assert_eq!(main_state.access_role, GoogleAccessRole::FreeBusyReader);
    assert!(!main_state.can_read_events());
    assert!(main_state.snapshot.is_none());
    assert!(main_state.selected);
    assert_eq!(main_state.style, CalendarStyle::new([7, 7, 7], 5));
    assert!(matches!(
        vault.begin_google_calendar_refresh(&key, &calendar_id(CAL_MAIN), &week_moscow()),
        Err(VaultError::GoogleInvalid(_))
    ));
}

// ---- T-006: mixed Yandex + Google appearance is one atomic vault write ----

fn google_target(
    account: &GoogleAccountKey,
    calendar: &str,
    generation: u64,
) -> CalendarCollectionTarget {
    CalendarCollectionTarget::new(
        CalendarSession::new(
            CalendarAccountKey::Google(account.clone()),
            SessionGeneration::new(generation),
        ),
        CalendarCollectionKey::Google(google_calendar_key(account, calendar)),
    )
    .expect("google collection belongs to its account session")
}

#[cfg(windows)]
#[test]
fn mixed_yandex_and_google_appearance_is_one_atomic_write_and_survives_restart() {
    let dir = TestDir::new("mixed-appearance");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (yandex_id, _yandex_key) = seed_yandex(&mut vault);
    let google = seed_google(&mut vault);
    let google_cal = google_calendar_key(&google, CAL_MAIN);
    let target = google_target(&google, CAL_MAIN, 42);
    assert_eq!(vault.google_style(&google_cal), Some(CalendarStyle::default()));

    let mixed = AppearanceUpdate {
        request: 7,
        appearance: CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside },
        collections: vec![CollectionAppearanceUpdate {
            profile: yandex_id,
            principal: Some(yandex_principal()),
            href: yandex_main(),
            visible: false,
            style: CalendarStyle::new([1, 2, 3], 8),
        }],
        google_collections: vec![GoogleAppearanceUpdate {
            target: target.clone(),
            visible: false,
            style: CalendarStyle::new([4, 5, 6], 7),
        }],
    };
    vault.set_appearance(&mixed).unwrap();
    assert_eq!(vault.appearance().gap, 8);
    assert_eq!(vault.appearance().weekdays, WeekdaysPlacement::Outside);
    assert_eq!(vault.style_records().len(), 1, "the Google style is not a Yandex style record");
    assert_eq!(vault.style_records()[0].provider, "yandex");
    assert_eq!(vault.google_style(&google_cal), Some(CalendarStyle::new([4, 5, 6], 7)));
    assert!(!vault.google_calendar(&google_cal).unwrap().visible);
    assert!(vault.google_calendar(&google_cal).unwrap().selected, "visibility is not subscription");
    assert!(!vault.store().calendars(yandex_id).unwrap()[0].visible);
    assert!(vault.store().calendars(yandex_id).unwrap()[0].selected);

    let after_good = fs::read(&path).unwrap();
    drop(vault);
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(
        reopened.appearance(),
        CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside }
    );
    assert_eq!(reopened.google_style(&google_cal), Some(CalendarStyle::new([4, 5, 6], 7)));
    assert!(!reopened.google_calendar(&google_cal).unwrap().visible);
    assert_eq!(reopened.style_records().len(), 1);
    assert!(!reopened.store().calendars(yandex_id).unwrap()[0].visible);
    assert_eq!(fs::read(&path).unwrap(), after_good);

    // A batch with a valid Yandex change plus a missing Google calendar is
    // refused whole: no partial store/appearance/style change, file untouched.
    let missing = google_target(&google, "missing-calendar", 42);
    let bad_target = AppearanceUpdate {
        request: 8,
        appearance: CalendarAppearance { gap: 3, weekdays: WeekdaysPlacement::Inside },
        collections: vec![CollectionAppearanceUpdate {
            profile: yandex_id,
            principal: Some(yandex_principal()),
            href: yandex_main(),
            visible: true,
            style: CalendarStyle::new([7, 7, 7], 7),
        }],
        google_collections: vec![GoogleAppearanceUpdate {
            target: missing,
            visible: true,
            style: CalendarStyle::new([9, 9, 9], 8),
        }],
    };
    assert!(matches!(
        reopened.set_appearance(&bad_target),
        Err(VaultError::AppearanceTarget)
    ));
    assert_eq!(fs::read(&path).unwrap(), after_good);
    assert_eq!(reopened.appearance().gap, 8);
    assert_eq!(reopened.google_style(&google_cal), Some(CalendarStyle::new([4, 5, 6], 7)));
    assert!(!reopened.google_calendar(&google_cal).unwrap().visible);
    assert!(!reopened.store().calendars(yandex_id).unwrap()[0].visible);
    assert_eq!(reopened.style_records().len(), 1);

    // An invalid Google thickness rejects the whole mixed batch too, never
    // clamping and never letting the valid Yandex half through.
    let mut bad_style = mixed.clone();
    bad_style.request = 9;
    bad_style.appearance.gap = 5;
    bad_style.collections[0].visible = true;
    bad_style.google_collections[0].style = CalendarStyle::new([4, 5, 6], 0);
    assert!(matches!(
        reopened.set_appearance(&bad_style),
        Err(VaultError::InvalidAppearance(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), after_good);
    assert_eq!(reopened.appearance().gap, 8);
    assert!(reopened.store().calendars(yandex_id).unwrap()[0].visible == false);

    // A duplicate Google target inside the same update is refused.
    let mut duplicate = mixed.clone();
    duplicate.request = 10;
    duplicate.google_collections.push(GoogleAppearanceUpdate {
        target: target.clone(),
        visible: true,
        style: CalendarStyle::default(),
    });
    assert!(matches!(
        reopened.set_appearance(&duplicate),
        Err(VaultError::InvalidAppearance(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), after_good);

    // The failed write keeps the old appearance, store, styles and Google
    // branch in memory and on disk; a retry of the same update succeeds.
    let retry = AppearanceUpdate {
        request: 11,
        appearance: CalendarAppearance { gap: 6, weekdays: WeekdaysPlacement::Inside },
        collections: vec![CollectionAppearanceUpdate {
            profile: yandex_id,
            principal: Some(yandex_principal()),
            href: yandex_main(),
            visible: true,
            style: CalendarStyle::new([2, 2, 2], 2),
        }],
        google_collections: vec![GoogleAppearanceUpdate {
            target: target.clone(),
            visible: true,
            style: CalendarStyle::new([3, 4, 5], 5),
        }],
    };
    let lock = lock_exclusively(&path);
    let error = reopened.set_appearance(&retry).unwrap_err();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    assert_eq!(reopened.appearance().gap, 8);
    assert_eq!(reopened.google_style(&google_cal), Some(CalendarStyle::new([4, 5, 6], 7)));
    assert!(!reopened.google_calendar(&google_cal).unwrap().visible);
    assert!(!reopened.store().calendars(yandex_id).unwrap()[0].visible);
    drop(lock);
    assert_eq!(fs::read(&path).unwrap(), after_good);
    reopened.set_appearance(&retry).unwrap();
    assert_eq!(reopened.appearance().gap, 6);
    assert_eq!(reopened.google_style(&google_cal), Some(CalendarStyle::new([3, 4, 5], 5)));
    assert!(reopened.google_calendar(&google_cal).unwrap().visible);
    assert!(reopened.store().calendars(yandex_id).unwrap()[0].visible);
    drop(reopened);

    let final_vault = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(final_vault.appearance().gap, 6);
    assert_eq!(final_vault.google_style(&google_cal), Some(CalendarStyle::new([3, 4, 5], 5)));
    assert!(final_vault.google_calendar(&google_cal).unwrap().visible);
    assert!(final_vault.store().calendars(yandex_id).unwrap()[0].visible);
}
