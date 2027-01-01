use super::vault::{encode_envelope, write_temp_ciphertext};
use super::*;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use url::Url;
use w_clock_calendar::{
    CalendarCollection, CalendarError, CalendarEvent, CalendarQueryResult, CalendarStore,
    CalendarWeek, Credentials, DateTime, HttpRequest, HttpResponse, NaiveDate, ProfileId,
    RefreshCompletion, RetryAfter, StoreError, Transport, TransportError, Tz, Utc, YandexDiscovery,
};

const ALICE: &str = "alice@example.test";
const BOB: &str = "bob@example.test";
const FAKE_PASSWORD: &str = "fake-application-password-not-a-real-secret";
const SECRET_TITLE: &str = "SECRET-EVENT-TITLE-DO-NOT-LOG";
const SECRET_WORK_TITLE: &str = "SECRET-WORK-TITLE-DO-NOT-LOG";
const ALICE_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/alice%40example.test/";
const ALICE_MAIN: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/main/";
const ALICE_WORK: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/work/";
const BOB_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/bob%40example.test/";
const BOB_MAIN: &str = "https://caldav.yandex.ru/calendars/bob%40example.test/main/";

const T0: SystemTime = UNIX_EPOCH;
const LOCK_FILE_NAME: &str = "calendar-vault.bin.lock";

fn expected_names() -> Vec<String> {
    vec![VAULT_FILE_NAME.to_owned(), LOCK_FILE_NAME.to_owned()]
}

struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        panic!("the vault tests must never touch the network");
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
            "w-clock-calendar-vault-{}-{label}-{id}",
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

fn url(value: &str) -> Url {
    Url::parse(value).unwrap()
}

fn week() -> CalendarWeek {
    CalendarWeek::from_monday(
        NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        "Europe/Moscow".parse::<Tz>().unwrap(),
    )
    .unwrap()
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|part| part == needle)
}

fn alice_discovery() -> YandexDiscovery {
    YandexDiscovery {
        principal: url(ALICE_PRINCIPAL),
        home_set: url("https://caldav.yandex.ru/calendars/"),
        calendars: vec![
            CalendarCollection {
                href: url(ALICE_MAIN),
                display_name: Some("SECRET-DISPLAY-MAIN".to_owned()),
            },
            CalendarCollection {
                href: url(ALICE_WORK),
                display_name: Some("SECRET-DISPLAY-WORK".to_owned()),
            },
        ],
    }
}

fn bob_discovery() -> YandexDiscovery {
    YandexDiscovery {
        principal: url(BOB_PRINCIPAL),
        home_set: url("https://caldav.yandex.ru/calendars/"),
        calendars: vec![CalendarCollection {
            href: url(BOB_MAIN),
            display_name: Some("SECRET-DISPLAY-BOB".to_owned()),
        }],
    }
}

fn query(week: &CalendarWeek, titles: &[&str]) -> CalendarQueryResult {
    let start = DateTime::<Utc>::from_timestamp(week.start_utc().timestamp() + 9 * 3600, 0).unwrap();
    let events = titles
        .iter()
        .enumerate()
        .map(|(index, title)| CalendarEvent {
            uid: format!("uid-{index}"),
            recurrence_id: None,
            title: (*title).to_owned(),
            location: None,
            start,
            end: DateTime::<Utc>::from_timestamp(start.timestamp() + 3600, 0).unwrap(),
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

fn alice_key() -> ProfileKey {
    ProfileKey::yandex(ALICE)
}

fn bob_key() -> ProfileKey {
    ProfileKey::yandex(BOB)
}

fn login(vault: &mut CalendarVault, email: &str) -> ProfileId {
    vault
        .login(Credentials::new(email, FAKE_PASSWORD).unwrap())
        .unwrap()
}

fn install_discovery(vault: &mut CalendarVault, profile: ProfileId, discovery: &YandexDiscovery) {
    let ticket = vault.begin_discovery(profile, T0).unwrap();
    let completion = vault
        .complete_discovery(ticket, Ok(discovery.clone()), T0)
        .unwrap();
    assert!(matches!(
        completion,
        w_clock_calendar::DiscoveryCompletion::Installed { .. }
    ));
}

fn refresh_success(
    vault: &mut CalendarVault,
    profile: ProfileId,
    href: &str,
    week: &CalendarWeek,
    titles: &[&str],
    at: SystemTime,
) {
    let ticket = vault.begin_refresh(profile, &url(href), week, at).unwrap();
    let completion = vault
        .complete(ticket, Ok(query(week, titles)), at)
        .unwrap();
    assert_eq!(
        completion,
        RefreshCompletion::Stored {
            events: titles.len()
        }
    );
}

/// Alice with her main collection selected and one persisted snapshot.
fn seed_alice(vault: &mut CalendarVault) -> (ProfileId, ProfileKey) {
    let id = login(vault, ALICE);
    let key = vault.profile_key(id).unwrap();
    assert_eq!(key, alice_key());
    install_discovery(vault, id, &alice_discovery());
    vault.set_selected(id, &url(ALICE_MAIN), true).unwrap();
    refresh_success(vault, id, ALICE_MAIN, &week(), &[SECRET_TITLE], T0);
    (id, key)
}

/// Alice with both collections selected and both snapshots present.
fn seed_alice_both(vault: &mut CalendarVault) -> (ProfileId, ProfileKey) {
    let id = login(vault, ALICE);
    install_discovery(vault, id, &alice_discovery());
    vault.set_selected(id, &url(ALICE_MAIN), true).unwrap();
    vault.set_selected(id, &url(ALICE_WORK), true).unwrap();
    refresh_success(vault, id, ALICE_MAIN, &week(), &[SECRET_TITLE], T0);
    refresh_success(vault, id, ALICE_WORK, &week(), &[SECRET_WORK_TITLE], T0);
    (id, vault.profile_key(id).unwrap())
}

/// Bob with his only collection selected and one persisted snapshot.
fn seed_bob(vault: &mut CalendarVault) -> (ProfileId, ProfileKey) {
    let id = login(vault, BOB);
    install_discovery(vault, id, &bob_discovery());
    vault.set_selected(id, &url(BOB_MAIN), true).unwrap();
    refresh_success(vault, id, BOB_MAIN, &week(), &["Bob event"], T0);
    (id, vault.profile_key(id).unwrap())
}

fn alice_titles(vault: &CalendarVault, id: ProfileId, href: &str) -> Option<Vec<String>> {
    vault
        .store()
        .snapshot(id, &url(href), &week())
        .map(|snapshot| snapshot.events().iter().map(|event| event.title.clone()).collect())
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

// ---- DPAPI --------------------------------------------------------------

#[cfg(windows)]
#[test]
fn dpapi_round_trips_fake_secret_bytes_for_the_current_user() {
    let plaintext = b"fake-login alice@example.test fake-password SECRET-EVENT-TITLE";
    let first = super::dpapi::protect(plaintext).unwrap();
    let second = super::dpapi::protect(plaintext).unwrap();
    assert_ne!(first, plaintext);
    assert!(!contains_bytes(&first, b"alice@example.test"));
    assert!(!contains_bytes(&first, b"SECRET-EVENT-TITLE"));
    assert!(!contains_bytes(&first, plaintext));
    assert_ne!(first, second, "DPAPI uses a fresh random key per call");
    assert_eq!(super::dpapi::unprotect(&first).unwrap(), plaintext);
    assert_eq!(super::dpapi::unprotect(&second).unwrap(), plaintext);
}

#[cfg(windows)]
#[test]
fn dpapi_reports_tampered_or_foreign_ciphertext() {
    let mut cipher = super::dpapi::protect(b"fake payload").unwrap();
    let middle = cipher.len() / 2;
    cipher[middle] ^= 0x01;
    assert!(super::dpapi::unprotect(&cipher).is_err());
    assert!(super::dpapi::unprotect(b"not a dpapi blob").is_err());
    assert!(super::dpapi::unprotect(&[]).is_err());
}

// ---- envelope basics -----------------------------------------------------

#[test]
fn vault_file_name_and_location_are_separate_from_the_schedule_files() {
    assert_eq!(VAULT_FILE_NAME, "calendar-vault.bin");
    assert_ne!(VAULT_FILE_NAME, "schedules.json");
    assert!(!VAULT_FILE_NAME.contains("schedule"));
    if let Some(path) = default_vault_path() {
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), VAULT_FILE_NAME);
        assert_eq!(
            path.parent().unwrap(),
            w_clock::storage::default_storage_dir().unwrap()
        );
    }
}

#[test]
fn a_missing_vault_is_empty_and_read_only_until_the_first_change() {
    let dir = TestDir::new("missing");
    let path = dir.vault_path();
    let vault = CalendarVault::open(&path, transport()).unwrap();
    assert!(vault.store().profiles().is_empty());
    assert!(vault.profile_keys().is_empty());
    assert!(vault.unfinished_profiles().is_empty());
    assert!(vault.pending_deletions().is_empty());
    assert!(!path.exists());
    // Only the separate permanent lock file exists; the vault file does not.
    assert_eq!(dir.names(), vec![LOCK_FILE_NAME.to_owned()]);
    assert_eq!(lock_path_for(&path), dir.path.join(LOCK_FILE_NAME));
}

#[test]
fn login_persists_one_new_profile_with_defaults_in_an_encrypted_envelope() {
    let dir = TestDir::new("login");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    // The login is stored normalized: a mixed-case address is the same account.
    let id = login(&mut vault, "Alice@Example.TEST");
    let key = vault.profile_key(id).unwrap();
    assert_eq!(key.provider(), "yandex");
    assert_eq!(key.login(), ALICE);
    assert_eq!(
        vault.settings(&key),
        Some(ProfileSettings {
            paused: false,
            interval_minutes: 5,
            unfinished: false,
            deleting: false,
        })
    );
    assert!(path.exists());
    let bytes = fs::read(&path).unwrap();
    assert!(!contains_bytes(&bytes, ALICE.as_bytes()));
    assert!(!contains_bytes(&bytes, FAKE_PASSWORD.as_bytes()));
    assert!(!contains_bytes(&bytes, b"profiles"));
    assert_eq!(dir.names(), expected_names());

    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![key.clone()]);
    let id = reopened.profile_id(&key).unwrap();
    assert_eq!(reopened.store().profile_login(id).unwrap(), ALICE);
    assert_eq!(reopened.settings(&key).unwrap().interval_minutes, 5);
    // The same normalized login again is not a duplicate account.
    let mut reopened = reopened;
    let again = login(&mut reopened, "ALICE@example.test");
    assert_eq!(reopened.store().profiles(), vec![again]);
    assert_eq!(reopened.profile_keys(), vec![key]);
}

#[test]
fn a_full_state_round_trip_preserves_selection_visibility_week_snapshot_and_settings() {
    let dir = TestDir::new("full");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let id = login(&mut vault, ALICE);
    install_discovery(&mut vault, id, &alice_discovery());
    vault.set_selected(id, &url(ALICE_MAIN), true).unwrap();
    vault.set_visible(id, &url(ALICE_MAIN), false).unwrap();
    let w = week();
    refresh_success(&mut vault, id, ALICE_MAIN, &w, &[SECRET_TITLE], now(50));
    let key = vault.profile_key(id).unwrap();
    vault.set_paused(&key, true).unwrap();
    vault.set_interval_minutes(&key, 30).unwrap();

    let bytes = fs::read(&path).unwrap();
    assert!(!contains_bytes(&bytes, SECRET_TITLE.as_bytes()));
    assert!(!contains_bytes(&bytes, b"SECRET-DISPLAY"));
    assert!(!contains_bytes(&bytes, ALICE.as_bytes()));
    assert!(!contains_bytes(&bytes, FAKE_PASSWORD.as_bytes()));

    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    let key = alice_key();
    assert_eq!(reopened.profile_keys(), vec![key.clone()]);
    let id = reopened.profile_id(&key).unwrap();
    assert_eq!(reopened.store().week(id).unwrap(), Some(w));
    let snapshot = reopened.store().snapshot(id, &url(ALICE_MAIN), &w).unwrap();
    assert_eq!(snapshot.events().len(), 1);
    assert_eq!(snapshot.events()[0].title, SECRET_TITLE);
    let calendars = reopened.store().calendars(id).unwrap();
    assert_eq!(calendars.len(), 2);
    assert!(calendars[0].selected);
    assert!(!calendars[0].visible);
    assert!(calendars[0].has_snapshot);
    assert!(!calendars[1].selected);
    assert_eq!(reopened.settings(&key).unwrap().paused, true);
    assert_eq!(reopened.settings(&key).unwrap().interval_minutes, 30);
    assert_eq!(dir.names(), expected_names());
}

#[test]
fn pause_and_interval_survive_restart_per_profile_and_reject_bad_values() {
    let dir = TestDir::new("settings");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let alice = login(&mut vault, ALICE);
    let bob = login(&mut vault, BOB);
    let akey = vault.profile_key(alice).unwrap();
    let bkey = vault.profile_key(bob).unwrap();
    vault.set_paused(&akey, true).unwrap();
    vault.set_interval_minutes(&akey, 15).unwrap();
    vault.set_interval_minutes(&bkey, 1).unwrap();

    // Invalid intervals are explicit errors and leave both memory and file be.
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        vault.set_interval_minutes(&akey, 0),
        Err(VaultError::InvalidInterval(0))
    ));
    assert!(matches!(
        vault.set_interval_minutes(&akey, 1441),
        Err(VaultError::InvalidInterval(1441))
    ));
    assert_eq!(vault.settings(&akey).unwrap().interval_minutes, 15);
    assert_eq!(fs::read(&path).unwrap(), before);

    // Unknown keys are refused without creating anything.
    let ghost = ProfileKey::yandex("nobody@example.test");
    assert!(matches!(
        vault.set_paused(&ghost, true),
        Err(VaultError::UnknownProfile)
    ));
    assert!(matches!(
        vault.set_interval_minutes(&ghost, 5),
        Err(VaultError::UnknownProfile)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);

    drop(vault);
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.settings(&akey).unwrap().paused);
    assert_eq!(reopened.settings(&akey).unwrap().interval_minutes, 15);
    assert!(!reopened.settings(&bkey).unwrap().paused);
    assert_eq!(reopened.settings(&bkey).unwrap().interval_minutes, 1);

    // Re-login with another letter case keeps the settings (stable login key).
    let again = login(&mut reopened, "Alice@EXAMPLE.test");
    let again_key = reopened.profile_key(again).unwrap();
    assert_eq!(again_key, akey);
    assert!(reopened.settings(&again_key).unwrap().paused);
    assert_eq!(reopened.settings(&again_key).unwrap().interval_minutes, 15);
}

// ---- corrupt / foreign files ---------------------------------------------

#[cfg(windows)]
#[test]
fn a_damaged_vault_is_an_explicit_error_and_is_never_overwritten() {
    let dir = TestDir::new("damaged");
    let path = dir.vault_path();

    // A foreign or damaged ciphertext: DPAPI unprotect fails.
    fs::write(&path, b"this is not a DPAPI blob").unwrap();
    let before = fs::read(&path).unwrap();
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::DpapiDecrypt(_)) => {}
        other => panic!("expected a decrypt error, got {:?}", other.err()),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(dir.names(), expected_names());

    // DPAPI succeeds but the plaintext is not JSON.
    write_protected(&path, b"not json at all");
    let before = fs::read(&path).unwrap();
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::Envelope(_)) => {}
        other => panic!("expected an envelope error, got {:?}", other.err()),
    }
    assert_eq!(fs::read(&path).unwrap(), before);

    // A newer envelope version is named as unsupported rather than damaged.
    write_protected(&path, br#"{"version":9}"#);
    let before = fs::read(&path).unwrap();
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::UnsupportedVersion(9)) => {}
        other => panic!("expected an unsupported version, got {:?}", other.err()),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(dir.names(), expected_names());
}

#[cfg(windows)]
#[test]
fn an_envelope_whose_store_and_settings_disagree_is_rejected_without_rewrite() {
    let dir = TestDir::new("mismatch");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let id = login(&mut vault, ALICE);
    install_discovery(&mut vault, id, &alice_discovery());
    drop(vault);

    let plaintext = read_protected(&path);
    let text = String::from_utf8(plaintext).unwrap();
    // Remove the only settings entry: the store still has the profile.
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["profiles"] = serde_json::Value::Array(Vec::new());
    let changed = serde_json::to_vec(&value).unwrap();
    write_protected(&path, &changed);
    let before = fs::read(&path).unwrap();
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::Envelope(label)) => assert_eq!(label, "store profile without settings"),
        other => panic!("expected an envelope error, got {:?}", other.err()),
    }
    assert_eq!(fs::read(&path).unwrap(), before);

    // Unknown fields in the settings entry are rejected as malformed.
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["profiles"][0]["extra"] = serde_json::Value::Bool(true);
    let changed = serde_json::to_vec(&value).unwrap();
    write_protected(&path, &changed);
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        CalendarVault::open(&path, transport()).err(),
        Some(VaultError::Envelope(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[cfg(windows)]
#[test]
fn an_envelope_with_an_invalid_interval_or_login_is_rejected() {
    let dir = TestDir::new("badmeta");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    login(&mut vault, ALICE);
    drop(vault);
    let text = String::from_utf8(read_protected(&path)).unwrap();

    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["profiles"][0]["interval_minutes"] = serde_json::json!(0);
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::Envelope("profile interval")) => {}
        other => panic!("expected an interval error, got {:?}", other.err()),
    }
    assert_eq!(fs::read(&path).unwrap(), before);

    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["profiles"][0]["login"] = serde_json::json!("ALICE@example.test");
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::Envelope("profile login")) => {}
        other => panic!("expected a login normalization error, got {:?}", other.err()),
    }
}

// ---- temporary file and write failure ------------------------------------

#[cfg(windows)]
#[test]
fn the_temporary_file_holds_only_ciphertext() {
    let dir = TestDir::new("temp");
    let path = dir.vault_path();
    let plaintext = b"fake plaintext SECRET-EVENT-TITLE alice@example.test fake-password";
    let cipher = super::dpapi::protect(plaintext).unwrap();
    let temp = write_temp_ciphertext(&path, &cipher, 7).unwrap();
    assert_eq!(fs::read(&temp).unwrap(), cipher);
    assert!(!contains_bytes(&fs::read(&temp).unwrap(), b"SECRET-EVENT-TITLE"));
    assert!(!contains_bytes(&fs::read(&temp).unwrap(), ALICE.as_bytes()));
    assert!(temp
        .file_name()
        .unwrap()
        .to_string_lossy()
        .ends_with(".tmp"));
    fs::remove_file(&temp).unwrap();
}

#[cfg(windows)]
#[test]
fn a_failed_write_leaves_the_previous_file_and_the_memory_state_untouched() {
    let dir = TestDir::new("lock");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);
    let before = fs::read(&path).unwrap();

    let lock = lock_exclusively(&path);
    let error = vault.set_paused(&key, true).unwrap_err();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    // The failed write changed nothing in memory.
    assert!(!vault.settings(&key).unwrap().paused);
    assert_eq!(alice_titles(&vault, id, ALICE_MAIN).unwrap(), vec![SECRET_TITLE]);
    drop(lock);
    // ... and nothing on disk; the temporary file was cleaned up too.
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(dir.names(), expected_names());

    // The same change succeeds after the obstacle is gone.
    vault.set_paused(&key, true).unwrap();
    assert!(vault.settings(&key).unwrap().paused);
}

#[cfg(windows)]
#[test]
fn a_begin_that_cannot_persist_the_unfinished_mark_issues_no_ticket() {
    let dir = TestDir::new("beginlock");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);
    let before = fs::read(&path).unwrap();
    let lock = lock_exclusively(&path);
    let error = vault
        .begin_refresh(id, &url(ALICE_MAIN), &week(), T0)
        .err()
        .unwrap();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    assert!(!vault.settings(&key).unwrap().unfinished);
    drop(lock);
    assert_eq!(fs::read(&path).unwrap(), before);

    // After the obstacle is gone the same begin works and really persisted
    // the unfinished mark before handing out the ticket.
    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), T0).unwrap();
    assert!(vault.settings(&key).unwrap().unfinished);
    vault.complete(ticket, Ok(query(&week(), &["after unlock"])), T0).unwrap();
    assert!(!vault.settings(&key).unwrap().unfinished);
}

#[cfg(windows)]
#[test]
fn a_completion_that_cannot_be_written_does_not_publish_success_or_lift_forbidden() {
    let dir = TestDir::new("completefail");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);

    // Drive main into the 403 forbid state: the old snapshot is gone.
    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    assert_eq!(
        vault.complete(ticket, Err(CalendarError::Forbidden), now(1)).unwrap(),
        RefreshCompletion::Failed { error: CalendarError::Forbidden }
    );
    assert!(vault.store().calendars(id).unwrap()[0].forbidden);
    assert!(alice_titles(&vault, id, ALICE_MAIN).is_none());
    assert!(!vault.settings(&key).unwrap().unfinished);

    // A later success must clear the prohibition - but only once it is saved.
    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(2)).unwrap();
    let unfinished_file = fs::read(&path).unwrap();
    let lock = lock_exclusively(&path);
    let error = vault
        .complete(ticket, Ok(query(&week(), &["new success"])), now(2))
        .unwrap_err();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    // The new success was NOT published: still forbidden, still no snapshot,
    // and the unfinished mark is still set.
    let list = vault.store().calendars(id).unwrap();
    assert!(list[0].forbidden);
    assert!(!list[0].has_snapshot);
    assert!(alice_titles(&vault, id, ALICE_MAIN).is_none());
    assert!(vault.settings(&key).unwrap().unfinished);
    drop(lock);
    assert_eq!(fs::read(&path).unwrap(), unfinished_file);
    assert_eq!(dir.names(), expected_names());

    // The failed completion did not change the store: a fresh ticket for the
    // same collection can now commit its success normally.
    assert!(alice_titles(&vault, id, ALICE_MAIN).is_none());
    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(2)).unwrap();
    let completion = vault
        .complete(ticket, Ok(query(&week(), &["new success"])), now(2))
        .unwrap();
    assert_eq!(completion, RefreshCompletion::Stored { events: 1 });
    let list = vault.store().calendars(id).unwrap();
    assert!(!list[0].forbidden);
    assert_eq!(alice_titles(&vault, id, ALICE_MAIN).unwrap(), vec!["new success"]);
    assert!(!vault.settings(&key).unwrap().unfinished);

    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    let id = reopened.profile_id(&key).unwrap();
    assert_eq!(alice_titles(&reopened, id, ALICE_MAIN).unwrap(), vec!["new success"]);
    assert!(!reopened.store().calendars(id).unwrap()[0].forbidden);
}

#[cfg(windows)]
#[test]
fn a_failed_write_after_401_still_hides_the_account_at_once_and_persist_retries_it() {
    let dir = TestDir::new("unauthfail");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);
    assert!(alice_titles(&vault, id, ALICE_MAIN).is_some());

    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    let lock = lock_exclusively(&path);
    let error = vault
        .complete(ticket, Err(CalendarError::Unauthorized), now(1))
        .unwrap_err();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    // A 401 hides the account and its snapshots immediately, even though the
    // durable write failed and was reported as an error.
    assert_eq!(vault.store().is_authorized(id), Ok(false));
    assert!(alice_titles(&vault, id, ALICE_MAIN).is_none());
    drop(lock);

    // Retrying the write of the already-applied protective state succeeds.
    vault.persist().unwrap();
    drop(vault);
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    let id = reopened.profile_id(&key).unwrap();
    assert_eq!(reopened.store().is_authorized(id), Ok(false));
    assert!(alice_titles(&reopened, id, ALICE_MAIN).is_none());
    // A restart does not silently lift the denial: no ticket for the account.
    let refused = reopened
        .begin_refresh(id, &url(ALICE_MAIN), &week(), now(10))
        .err()
        .unwrap();
    assert!(matches!(
        refused,
        VaultError::Store(StoreError::Unauthorized)
    ));
}

// ---- persisted access state ----------------------------------------------

#[test]
fn unauthorized_401_stays_hidden_after_restart() {
    let dir = TestDir::new("401");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);
    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), T0).unwrap();
    let completion = vault
        .complete(ticket, Err(CalendarError::Unauthorized), T0)
        .unwrap();
    assert_eq!(completion, RefreshCompletion::Failed { error: CalendarError::Unauthorized });
    assert!(!vault.store().is_authorized(id).unwrap());
    assert!(alice_titles(&vault, id, ALICE_MAIN).is_none());
    assert!(!vault.settings(&key).unwrap().unfinished);

    drop(vault);
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    let id = reopened.profile_id(&key).unwrap();
    assert_eq!(reopened.store().is_authorized(id), Ok(false));
    assert!(alice_titles(&reopened, id, ALICE_MAIN).is_none());
    assert!(reopened.store().calendars(id).is_err());
    assert!(matches!(
        reopened.begin_refresh(id, &url(ALICE_MAIN), &week(), T0).err(),
        Some(VaultError::Store(StoreError::Unauthorized))
    ));
    assert!(!reopened.settings(&key).unwrap().unfinished);
}

#[test]
fn forbidden_403_hides_only_that_collection_and_stays_forbidden_after_restart() {
    let dir = TestDir::new("403");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice_both(&mut vault);
    assert_eq!(
        alice_titles(&vault, id, ALICE_MAIN).unwrap(),
        vec![SECRET_TITLE]
    );
    assert_eq!(
        alice_titles(&vault, id, ALICE_WORK).unwrap(),
        vec![SECRET_WORK_TITLE]
    );

    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), T0).unwrap();
    let completion = vault
        .complete(ticket, Err(CalendarError::Forbidden), T0)
        .unwrap();
    assert_eq!(completion, RefreshCompletion::Failed { error: CalendarError::Forbidden });
    let list = vault.store().calendars(id).unwrap();
    let main = list.iter().find(|c| c.href == url(ALICE_MAIN)).unwrap();
    assert!(main.forbidden);
    assert!(!main.has_snapshot);
    assert!(alice_titles(&vault, id, ALICE_MAIN).is_none());
    assert_eq!(
        alice_titles(&vault, id, ALICE_WORK).unwrap(),
        vec![SECRET_WORK_TITLE]
    );
    assert!(!vault.settings(&key).unwrap().unfinished);

    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    let id = reopened.profile_id(&key).unwrap();
    let list = reopened.store().calendars(id).unwrap();
    let main = list.iter().find(|c| c.href == url(ALICE_MAIN)).unwrap();
    assert!(main.forbidden);
    assert!(!main.has_snapshot);
    assert!(alice_titles(&reopened, id, ALICE_MAIN).is_none());
    assert_eq!(
        alice_titles(&reopened, id, ALICE_WORK).unwrap(),
        vec![SECRET_WORK_TITLE]
    );
    assert!(reopened.store().is_authorized(id).unwrap());
}

#[test]
fn a_retry_after_deadline_is_persisted_across_restart() {
    let dir = TestDir::new("retry");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);
    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(100)).unwrap();
    let completion = vault
        .complete(
            ticket,
            Err(CalendarError::RateLimited {
                status: 429,
                retry_after: Some(RetryAfter::Seconds(120)),
            }),
            now(100),
        )
        .unwrap();
    assert!(matches!(completion, RefreshCompletion::Failed { .. }));
    assert_eq!(vault.store().retry_until(id), Some(now(220)));
    // A temporary limit keeps the previous snapshot.
    assert_eq!(alice_titles(&vault, id, ALICE_MAIN).unwrap(), vec![SECRET_TITLE]);
    assert!(!vault.settings(&key).unwrap().unfinished);

    drop(vault);
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    let id = reopened.profile_id(&key).unwrap();
    assert_eq!(reopened.store().retry_until(id), Some(now(220)));
    let refused = reopened
        .begin_refresh(id, &url(ALICE_MAIN), &week(), now(160))
        .err()
        .unwrap();
    match refused {
        VaultError::Store(StoreError::RateLimited { status, .. }) => assert_eq!(status, 429),
        other => panic!("expected a retry-after refusal, got {other:?}"),
    }
    // The refused begin changed nothing; after the deadline the gate expires.
    assert!(!reopened.settings(&key).unwrap().unfinished);
    let ticket = reopened
        .begin_refresh(id, &url(ALICE_MAIN), &week(), now(221))
        .unwrap();
    assert!(reopened.settings(&key).unwrap().unfinished);
    reopened
        .complete(ticket, Ok(query(&week(), &["after retry"])), now(221))
        .unwrap();
    assert!(!reopened.settings(&key).unwrap().unfinished);
}

// ---- unfinished cycles ---------------------------------------------------

#[test]
fn begin_persists_unfinished_and_completion_clears_it_in_the_same_envelope() {
    let dir = TestDir::new("unfinished");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);
    assert!(!vault.settings(&key).unwrap().unfinished);

    let ticket = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    assert!(vault.settings(&key).unwrap().unfinished);
    // The mark is already on disk before any result. A second CalendarVault
    // is refused by the writer lock now, so inspect the decrypted envelope
    // directly: unfinished is true while the old snapshot is still embedded.
    let plaintext = super::dpapi::unprotect(&fs::read(&path).unwrap()).unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&plaintext).unwrap();
    assert_eq!(envelope["profiles"][0]["unfinished"], serde_json::json!(true));
    assert!(envelope["store"]
        .as_str()
        .unwrap()
        .contains("SECRET-EVENT-TITLE"));

    let completion = vault
        .complete(ticket, Ok(query(&week(), &["fresh"])), now(1))
        .unwrap();
    assert_eq!(completion, RefreshCompletion::Stored { events: 1 });
    assert!(!vault.settings(&key).unwrap().unfinished);
    assert_eq!(alice_titles(&vault, id, ALICE_MAIN).unwrap(), vec!["fresh"]);

    // Discovery has the same durable pre-network mark.
    let ticket = vault.begin_discovery(id, now(2)).unwrap();
    assert!(vault.settings(&key).unwrap().unfinished);
    vault.complete_discovery(ticket, Ok(alice_discovery()), now(2)).unwrap();
    assert!(!vault.settings(&key).unwrap().unfinished);
}

#[test]
fn an_interrupted_refresh_hides_all_snapshots_of_that_profile_only() {
    let dir = TestDir::new("crash");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, akey) = seed_alice_both(&mut vault);
    let (bob, bkey) = seed_bob(&mut vault);
    let _ = bob;
    assert!(alice_titles(&vault, alice, ALICE_MAIN).is_some());
    assert!(alice_titles(&vault, alice, ALICE_WORK).is_some());

    // A ticket is issued and then the process "dies" without a completion.
    let _ticket = vault.begin_refresh(alice, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    assert!(vault.settings(&akey).unwrap().unfinished);
    drop(vault);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.unfinished_profiles(), vec![akey.clone()]);
    assert!(reopened.settings(&akey).unwrap().unfinished);
    assert!(!reopened.settings(&bkey).unwrap().unfinished);
    let alice = reopened.profile_id(&akey).unwrap();
    let bob = reopened.profile_id(&bkey).unwrap();

    // Both Alice collections lost their cache; Bob is untouched.
    assert!(alice_titles(&reopened, alice, ALICE_MAIN).is_none());
    assert!(alice_titles(&reopened, alice, ALICE_WORK).is_none());
    let list = reopened.store().calendars(alice).unwrap();
    assert!(list.iter().all(|calendar| !calendar.has_snapshot));
    assert_eq!(alice_titles(&reopened, bob, BOB_MAIN).unwrap(), vec!["Bob event"]);
    assert_eq!(reopened.unfinished_profiles(), vec![akey.clone()]);
    // Selection, week and authorization of Alice stay as they were.
    assert!(reopened.store().is_authorized(alice).unwrap());
    assert_eq!(reopened.store().week(alice).unwrap(), Some(week()));
    assert!(list.iter().all(|calendar| calendar.selected));

    // The next successful cycle fills the cache again and clears the mark.
    refresh_success(&mut reopened, alice, ALICE_MAIN, &week(), &["alice again"], now(2));
    assert!(!reopened.settings(&akey).unwrap().unfinished);
    assert!(alice_titles(&reopened, alice, ALICE_WORK).is_none());
    drop(reopened);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    let alice = reopened.profile_id(&akey).unwrap();
    assert_eq!(alice_titles(&reopened, alice, ALICE_MAIN).unwrap(), vec!["alice again"]);
    assert_eq!(alice_titles(&reopened, alice, ALICE_WORK).is_none(), true);
}

#[test]
fn unfinished_operations_of_two_profiles_are_independent() {
    let dir = TestDir::new("independent");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, akey) = seed_alice(&mut vault);
    let (bob, bkey) = seed_bob(&mut vault);

    let ticket_a = vault.begin_refresh(alice, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    assert!(vault.settings(&akey).unwrap().unfinished);
    assert!(!vault.settings(&bkey).unwrap().unfinished);

    let ticket_b = vault.begin_refresh(bob, &url(BOB_MAIN), &week(), now(1)).unwrap();
    assert!(vault.settings(&akey).unwrap().unfinished);
    assert!(vault.settings(&bkey).unwrap().unfinished);

    // Completing Alice clears only Alice's mark.
    vault.complete(ticket_a, Ok(query(&week(), &["alice two"])), now(1)).unwrap();
    assert!(!vault.settings(&akey).unwrap().unfinished);
    assert!(vault.settings(&bkey).unwrap().unfinished);
    let _ticket_b = ticket_b;

    // Die with Bob's request unfinished: only Bob's cache is dropped.
    drop(vault);
    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.unfinished_profiles(), vec![bkey.clone()]);
    let alice = reopened.profile_id(&akey).unwrap();
    let bob = reopened.profile_id(&bkey).unwrap();
    assert_eq!(
        alice_titles(&reopened, alice, ALICE_MAIN).unwrap(),
        vec!["alice two"]
    );
    assert!(alice_titles(&reopened, bob, BOB_MAIN).is_none());
    assert!(!reopened.settings(&akey).unwrap().unfinished);
    assert!(reopened.settings(&bkey).unwrap().unfinished);

    // Bob can be checked again independently of Alice's intact snapshot.
    refresh_success(&mut reopened, bob, BOB_MAIN, &week(), &["bob fresh"], now(2));
    assert!(!reopened.settings(&bkey).unwrap().unfinished);
    assert_eq!(alice_titles(&reopened, alice, ALICE_MAIN).unwrap(), vec!["alice two"]);
    assert_eq!(alice_titles(&reopened, bob, BOB_MAIN).unwrap(), vec!["bob fresh"]);
}

// ---- disconnect -----------------------------------------------------------

#[test]
fn disconnect_invalidates_the_inflight_ticket_and_removes_only_that_profile() {
    let dir = TestDir::new("disconnect");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, akey) = seed_alice(&mut vault);
    let (bob, bkey) = seed_bob(&mut vault);

    let ticket = vault.begin_refresh(alice, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    vault.disconnect(&akey).unwrap();

    assert_eq!(vault.profile_id(&akey), None);
    assert_eq!(vault.settings(&akey), None);
    assert!(vault.pending_deletions().is_empty());
    assert!(vault.profile_id(&bkey).is_some());
    // The late answer to the invalidated ticket changes nothing.
    let error = vault
        .complete(ticket, Ok(query(&week(), &["late answer"])), now(2))
        .err()
        .unwrap();
    assert!(matches!(error, VaultError::Store(StoreError::StaleTicket)));
    assert_eq!(alice_titles(&vault, bob, BOB_MAIN).unwrap(), vec!["Bob event"]);

    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![bkey.clone()]);
    assert_eq!(reopened.settings(&akey), None);
    let bob = reopened.profile_id(&bkey).unwrap();
    assert_eq!(alice_titles(&reopened, bob, BOB_MAIN).unwrap(), vec!["Bob event"]);

    // After a confirmed disconnect the same login starts from default settings.
    let mut reopened = reopened;
    let again = login(&mut reopened, ALICE);
    let key = reopened.profile_key(again).unwrap();
    assert_eq!(key, akey);
    assert!(!reopened.settings(&key).unwrap().paused);
    assert_eq!(reopened.settings(&key).unwrap().interval_minutes, 5);
    assert!(reopened.store().calendars(again).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn a_failed_disconnect_stays_pending_and_retry_finishes_it() {
    let dir = TestDir::new("disconnectfail");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, akey) = seed_alice(&mut vault);
    let (_bob, bkey) = seed_bob(&mut vault);
    let ticket = vault.begin_refresh(alice, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    drop(ticket); // the old ticket is only a handle; dropping it is not required

    let lock = lock_exclusively(&path);
    let error = vault.disconnect(&akey).unwrap_err();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    // Answers were invalidated before the failed write and the deletion is
    // pending: hidden, not auto-started, retryable.
    assert_eq!(vault.profile_id(&akey), None);
    assert_eq!(vault.pending_deletions(), vec![akey.clone()]);
    assert!(vault.settings(&akey).unwrap().deleting);
    assert!(!vault.settings(&bkey).unwrap().deleting);
    assert!(vault.profile_id(&bkey).is_some());
    let late = vault.begin_refresh(alice, &url(ALICE_MAIN), &week(), now(2));
    assert!(matches!(late, Err(VaultError::UnknownProfile)));
    drop(lock);

    assert!(matches!(
        vault.retry_disconnect(&akey),
        Ok(())
    ));
    assert!(vault.pending_deletions().is_empty());
    assert_eq!(vault.settings(&akey), None);
    assert!(matches!(
        vault.retry_disconnect(&akey),
        Err(VaultError::UnknownProfile)
    ));
    assert!(matches!(
        vault.retry_disconnect(&bkey),
        Err(VaultError::NotDeleting)
    ));

    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![bkey]);
}

#[cfg(windows)]
#[test]
fn a_durable_deletion_tombstone_hides_the_account_until_retry_finishes() {
    let dir = TestDir::new("tombstone");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, akey) = seed_alice(&mut vault);
    let (_bob, bkey) = seed_bob(&mut vault);
    let _ = alice;

    // Simulate a crash between phase 1 (tombstone saved) and phase 2 (final
    // replacement): the envelope still embeds Alice but its settings say
    // deleting.
    vault.meta.get_mut(&akey).unwrap().deleting = true;
    vault.meta.get_mut(&akey).unwrap().unfinished = false;
    let store = vault.store.clone();
    let meta = vault.meta.clone();
    vault.save_state(&store, &meta).unwrap();
    drop(vault);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.pending_deletions(), vec![akey.clone()]);
    assert_eq!(reopened.profile_id(&akey), None);
    assert_eq!(reopened.profile_keys(), vec![bkey.clone()]);
    assert!(reopened.settings(&akey).unwrap().deleting);
    // The account is not worked on automatically and cannot log in until the
    // deletion is retried.
    assert!(matches!(
        reopened.login(Credentials::new(ALICE, FAKE_PASSWORD).unwrap()),
        Err(VaultError::DeletionPending)
    ));
    let bob = reopened.profile_id(&bkey).unwrap();
    assert_eq!(alice_titles(&reopened, bob, BOB_MAIN).unwrap(), vec!["Bob event"]);

    reopened.retry_disconnect(&akey).unwrap();
    assert!(reopened.pending_deletions().is_empty());
    assert_eq!(reopened.settings(&akey), None);
    drop(reopened);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![bkey.clone()]);
    assert_eq!(reopened.pending_deletions(), Vec::new());
}

// ---- error text -----------------------------------------------------------

#[cfg(windows)]
#[test]
fn errors_and_profile_keys_never_repeat_fake_credentials_or_event_text() {
    let dir = TestDir::new("secrets");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (_id, key) = seed_alice(&mut vault);

    // The key debugging never prints the address.
    let debug_key = format!("{key:?}");
    assert!(!debug_key.contains(ALICE));
    assert!(debug_key.contains("<redacted>"));

    // A write error carries only the action, path and OS error.
    let lock = lock_exclusively(&path);
    let error = vault.set_paused(&key, true).unwrap_err();
    let text = format!("{error} {error:?}");
    assert!(!text.contains(ALICE));
    assert!(!text.contains(FAKE_PASSWORD));
    assert!(!text.contains(SECRET_TITLE));
    drop(lock);
    drop(vault);

    // Corruption errors carry no decrypted or encrypted content either.
    fs::write(&path, b"garbage that is not dpapi").unwrap();
    let error = match CalendarVault::open(&path, transport()) {
        Err(error) => error,
        Ok(_) => panic!("expected a decrypt error"),
    };
    let text = format!("{error} {error:?}");
    assert!(!text.contains(ALICE));
    assert!(!text.contains(FAKE_PASSWORD));
    assert!(!text.contains(SECRET_TITLE));
}

// ---- direct envelope helpers ---------------------------------------------

#[test]
fn the_envelope_keeps_the_store_export_text_byte_for_byte() {
    let mut store = CalendarStore::new(transport());
    let id = store.login(Credentials::new(ALICE, FAKE_PASSWORD).unwrap());
    let meta = BTreeMap::from([(alice_key(), super::vault::ProfileMeta::new(ALICE))]);
    let encoded = encode_envelope(&store, &meta, CalendarAppearance::default(), &[]).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(value["version"], VAULT_VERSION);
    assert_eq!(
        value["store"].as_str().unwrap().as_bytes(),
        store.export_state().to_bytes().as_slice()
    );
    assert_eq!(value["profiles"][0]["login"], ALICE);
    assert_eq!(value["profiles"][0]["interval_minutes"], 5);
    assert_eq!(value["profiles"][0]["paused"], false);
    let _ = id;
}


#[cfg(windows)]
#[test]
fn a_discovery_result_that_cannot_be_written_is_not_published() {
    let dir = TestDir::new("discoveryfail");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let id = login(&mut vault, ALICE);
    install_discovery(&mut vault, id, &alice_discovery());
    let key = vault.profile_key(id).unwrap();
    assert_eq!(vault.store().calendars(id).unwrap().len(), 2);

    let ticket = vault.begin_discovery(id, now(1)).unwrap();
    assert!(vault.settings(&key).unwrap().unfinished);
    let mut narrower = alice_discovery();
    narrower.calendars.truncate(1);
    let lock = lock_exclusively(&path);
    let error = vault
        .complete_discovery(ticket, Ok(narrower.clone()), now(1))
        .unwrap_err();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    // The new list was not published and the unfinished mark is still set.
    assert_eq!(vault.store().calendars(id).unwrap().len(), 2);
    assert!(vault.settings(&key).unwrap().unfinished);
    drop(lock);

    let ticket = vault.begin_discovery(id, now(2)).unwrap();
    vault.complete_discovery(ticket, Ok(narrower), now(2)).unwrap();
    assert_eq!(vault.store().calendars(id).unwrap().len(), 1);
    assert!(!vault.settings(&key).unwrap().unfinished);
}

#[test]
fn a_stale_ticket_changes_nothing_and_does_not_clear_the_new_unfinished_mark() {
    let dir = TestDir::new("stale");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (id, key) = seed_alice(&mut vault);
    let first = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    let second = vault.begin_refresh(id, &url(ALICE_MAIN), &week(), now(1)).unwrap();
    let error = vault
        .complete(first, Ok(query(&week(), &["stale"])), now(1))
        .unwrap_err();
    assert!(matches!(error, VaultError::Store(StoreError::StaleTicket)));
    assert_eq!(alice_titles(&vault, id, ALICE_MAIN).unwrap(), vec![SECRET_TITLE]);
    assert!(vault.settings(&key).unwrap().unfinished);

    let completion = vault
        .complete(second, Ok(query(&week(), &["current"])), now(1))
        .unwrap();
    assert_eq!(completion, RefreshCompletion::Stored { events: 1 });
    assert_eq!(alice_titles(&vault, id, ALICE_MAIN).unwrap(), vec!["current"]);
    assert!(!vault.settings(&key).unwrap().unfinished);
}

// ---- exclusive writer guard ----------------------------------------------

#[test]
fn a_second_vault_instance_is_refused_and_drop_releases_the_lock_without_resurrecting_a_deleted_profile() {
    let dir = TestDir::new("singlewriter");
    let path = dir.vault_path();
    let mut first = CalendarVault::open(&path, transport()).unwrap();
    let (alice, akey) = seed_alice(&mut first);
    let (_bob, bkey) = seed_bob(&mut first);
    first.disconnect(&akey).unwrap();
    assert_eq!(first.profile_id(&akey), None);
    let _ = alice;

    // A second window instance cannot even read the file while the first
    // instance is alive; it certainly cannot save stale state back.
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::Locked(lock)) => assert_eq!(lock, lock_path_for(&path)),
        other => panic!("a second vault instance must be refused, got {:?}", other.err()),
    }
    assert_eq!(first.profile_keys(), vec![bkey.clone()]);
    // The refused attempt did not disturb the live guard.
    first.set_paused(&bkey, true).unwrap();

    drop(first);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![bkey.clone()]);
    assert_eq!(reopened.settings(&akey), None);
    assert_eq!(reopened.profile_id(&akey), None);
    assert!(reopened.settings(&bkey).unwrap().paused);
    drop(reopened);
    // The guard is released on drop, so the next instance opens normally.
    let again = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(again.profile_keys(), vec![bkey]);
    assert_eq!(again.settings(&akey), None);
}

#[cfg(windows)]
#[test]
fn after_a_failed_disconnect_a_write_of_b_keeps_the_envelope_readable_and_a_hidden() {
    let dir = TestDir::new("disconnectfail-write");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (_alice, akey) = seed_alice(&mut vault);
    let (_bob, bkey) = seed_bob(&mut vault);
    let lock = lock_exclusively(&path);
    assert!(vault.disconnect(&akey).is_err());
    drop(lock);

    // After the failed disconnect the in-memory tombstone already has no
    // profile in the store.
    assert_eq!(vault.profile_id(&akey), None);
    assert_eq!(vault.profile_keys(), vec![bkey.clone()]);
    assert!(vault.pending_deletions().contains(&akey));
    assert!(vault.settings(&akey).unwrap().deleting);

    // Any write of B saves the tombstone envelope; it must stay readable.
    vault.set_paused(&bkey, true).unwrap();
    assert!(vault.settings(&bkey).unwrap().paused);
    drop(vault);

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![bkey.clone()]);
    assert_eq!(reopened.profile_id(&akey), None);
    assert_eq!(reopened.pending_deletions(), vec![akey.clone()]);
    assert!(reopened.settings(&akey).unwrap().deleting);
    assert!(reopened.settings(&bkey).unwrap().paused);
    let bob = reopened.profile_id(&bkey).unwrap();
    assert_eq!(alice_titles(&reopened, bob, BOB_MAIN).unwrap(), vec!["Bob event"]);

    // B still works after such an intermediate write, and the tombstone can
    // still be finished afterwards.
    refresh_success(&mut reopened, bob, BOB_MAIN, &week(), &["Bob after"], now(2));
    reopened.retry_disconnect(&akey).unwrap();
    drop(reopened);
    let after = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(after.profile_keys(), vec![bkey.clone()]);
    assert!(after.pending_deletions().is_empty());
    assert_eq!(after.settings(&akey), None);
    let bob = after.profile_id(&bkey).unwrap();
    assert_eq!(alice_titles(&after, bob, BOB_MAIN).unwrap(), vec!["Bob after"]);
}

#[cfg(windows)]
#[test]
fn after_a_failed_disconnect_persist_keeps_the_envelope_readable_without_restoring_a() {
    let dir = TestDir::new("disconnectfail-persist");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (_alice, akey) = seed_alice(&mut vault);
    let (_bob, bkey) = seed_bob(&mut vault);
    let lock = lock_exclusively(&path);
    assert!(vault.disconnect(&akey).is_err());
    drop(lock);
    assert_eq!(vault.profile_id(&akey), None);

    // The explicit retry of the write must also produce a readable envelope.
    vault.persist().unwrap();
    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.profile_keys(), vec![bkey.clone()]);
    assert_eq!(reopened.profile_id(&akey), None);
    assert_eq!(reopened.pending_deletions(), vec![akey.clone()]);
    assert!(reopened.settings(&akey).unwrap().deleting);
    let bob = reopened.profile_id(&bkey).unwrap();
    assert_eq!(alice_titles(&reopened, bob, BOB_MAIN).unwrap(), vec!["Bob event"]);
}

// ---- bounded retry of the atomic replace ---------------------------------

#[test]
fn a_transient_atomic_replace_failure_retries_only_the_same_attempt_and_succeeds() {
    let mut script = [Some(5), Some(32), Some(33), None].into_iter();
    let mut attempts = 0usize;
    let mut waits: Vec<Duration> = Vec::new();
    let result = super::vault::retry_transient_replace(
        || {
            attempts += 1;
            match script.next().expect("script exhausted") {
                Some(code) => Err(io::Error::from_raw_os_error(code)),
                None => Ok(()),
            }
        },
        |delay| waits.push(delay),
    );
    assert!(result.is_ok());
    assert_eq!(attempts, 4);
    assert_eq!(
        waits,
        super::vault::REPLACE_RETRY_DELAYS_MS
            .iter()
            .map(|ms| Duration::from_millis(*ms))
            .collect::<Vec<_>>()
    );
    assert!(waits.iter().sum::<Duration>() <= Duration::from_millis(100));
    assert_eq!(super::vault::REPLACE_RETRY_DELAYS_MS.iter().sum::<u64>(), 90);
}

#[test]
fn a_permanent_atomic_replace_failure_is_returned_after_the_bounded_budget() {
    for code in [5, 32, 33] {
        let mut attempts = 0usize;
        let mut waits = 0usize;
        let error = super::vault::retry_transient_replace(
            || {
                attempts += 1;
                Err::<(), io::Error>(io::Error::from_raw_os_error(code))
            },
            |_| waits += 1,
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(code));
        assert_eq!(attempts, 1 + super::vault::REPLACE_RETRY_DELAYS_MS.len());
        assert_eq!(waits, super::vault::REPLACE_RETRY_DELAYS_MS.len());
    }
}

#[test]
fn other_atomic_replace_errors_are_not_retried() {
    for code in [2, 3, 80, 87, 123, 1005] {
        let mut attempts = 0usize;
        let mut waits = 0usize;
        let error = super::vault::retry_transient_replace(
            || {
                attempts += 1;
                Err::<(), io::Error>(io::Error::from_raw_os_error(code))
            },
            |_| waits += 1,
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(code));
        assert_eq!(attempts, 1);
        assert_eq!(waits, 0);
    }

    // A retryable error followed by a different one: stop at the new error.
    let mut script = [Some(5), Some(3), Some(5)].into_iter();
    let mut attempts = 0usize;
    let mut waits = 0usize;
    let error = super::vault::retry_transient_replace(
        || {
            attempts += 1;
            match script.next().expect("script exhausted") {
                Some(code) => Err(io::Error::from_raw_os_error(code)),
                None => Ok(()),
            }
        },
        |_| waits += 1,
    )
    .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(3));
    assert_eq!(attempts, 2);
    assert_eq!(waits, 1);
}

// ---- T-009 appearance and per-calendar styles -----------------------------

fn appearance_change(
    profile: ProfileId,
    principal: &str,
    href: &str,
    visible: bool,
    color: [u8; 3],
    thickness: u8,
) -> AppearanceUpdate {
    AppearanceUpdate {
        request: 0,
        appearance: CalendarAppearance {
            gap: 5,
            weekdays: WeekdaysPlacement::Outside,
        },
        collections: vec![CollectionAppearanceUpdate {
            profile,
            principal: Some(url(principal)),
            href: url(href),
            visible,
            style: CalendarStyle::new(color, thickness),
        }],
        google_collections: Vec::new(),
    }
}

#[cfg(windows)]
#[test]
fn appearance_and_calendar_style_round_trip_through_the_same_dpapi_envelope() {
    let dir = TestDir::new("appearance");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, alice_key) = seed_alice(&mut vault);
    let bob = login(&mut vault, BOB);
    install_discovery(&mut vault, bob, &bob_discovery());
    let update = appearance_change(
        alice,
        ALICE_PRINCIPAL,
        ALICE_MAIN,
        false,
        [10, 20, 30],
        8,
    );
    vault.set_appearance(&update).unwrap();
    assert_eq!(
        vault.appearance(),
        CalendarAppearance { gap: 5, weekdays: WeekdaysPlacement::Outside }
    );
    assert_eq!(vault.style_records().len(), 1);
    let record = &vault.style_records()[0];
    assert_eq!(record.provider, "yandex");
    assert_eq!(record.login, alice_key.login());
    assert_eq!(record.principal, ALICE_PRINCIPAL);
    assert_eq!(record.href, ALICE_MAIN);
    assert_eq!(record.color, [10, 20, 30]);
    assert_eq!(record.thickness, 8);
    // Visibility is a display preference only: the subscription is untouched.
    let calendars = vault.store().calendars(alice).unwrap();
    let main = calendars.iter().find(|c| c.href == url(ALICE_MAIN)).unwrap();
    assert!(main.selected);
    assert!(!main.visible);
    // The other account keeps its default visibility and has no style.
    assert!(vault.store().calendars(bob).unwrap()[0].selected == false);
    assert!(vault.store().calendars(bob).unwrap()[0].visible);

    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(
        reopened.appearance(),
        CalendarAppearance { gap: 5, weekdays: WeekdaysPlacement::Outside }
    );
    assert_eq!(reopened.style_records().len(), 1);
    assert_eq!(reopened.style_records()[0].thickness, 8);
    assert!(!reopened
        .store()
        .calendars(alice)
        .unwrap()
        .iter()
        .find(|c| c.href == url(ALICE_MAIN))
        .unwrap()
        .visible);
    assert_eq!(dir.names(), expected_names());
}

#[cfg(windows)]
#[test]
fn a_version_one_envelope_loads_with_defaults_and_is_upgraded_on_the_next_write() {
    let dir = TestDir::new("legacy-appearance");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let _ = seed_alice(&mut vault);
    drop(vault);

    let mut value: serde_json::Value =
        serde_json::from_slice(&read_protected(&path)).unwrap();
    value["version"] = serde_json::json!(super::vault::LEGACY_VAULT_VERSION);
    value.as_object_mut().unwrap().remove("appearance");
    value.as_object_mut().unwrap().remove("styles");
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();

    let mut reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.appearance(), CalendarAppearance::default());
    assert!(reopened.style_records().is_empty());
    assert_eq!(reopened.profile_keys(), vec![alice_key()]);
    // Opening a legacy file is read-only; the next successful write is v2.
    assert_eq!(fs::read(&path).unwrap(), before);
    let key = reopened.profile_keys().remove(0);
    reopened.set_paused(&key, true).unwrap();
    let after: serde_json::Value =
        serde_json::from_slice(&read_protected(&path)).unwrap();
    assert_eq!(after["version"], serde_json::json!(VAULT_VERSION));
    assert_eq!(after["appearance"]["gap"], serde_json::json!(2));
    assert_eq!(after["appearance"]["weekdays"], serde_json::json!("inside"));
}

#[cfg(windows)]
#[test]
fn an_invalid_or_stale_appearance_update_writes_nothing_and_keeps_old_values() {
    let dir = TestDir::new("bad-appearance");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, _key) = seed_alice(&mut vault);
    let before = fs::read(&path).unwrap();

    let mut bad_gap = appearance_change(alice, ALICE_PRINCIPAL, ALICE_MAIN, false, [1, 2, 3], 8);
    bad_gap.appearance.gap = 9;
    assert!(matches!(
        vault.set_appearance(&bad_gap),
        Err(VaultError::InvalidAppearance(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(vault.appearance(), CalendarAppearance::default());

    let mut bad_thickness = appearance_change(alice, ALICE_PRINCIPAL, ALICE_MAIN, false, [1, 2, 3], 0);
    assert!(matches!(
        vault.set_appearance(&bad_thickness),
        Err(VaultError::InvalidAppearance(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    // Even the valid shared gap in that rejected command was not applied.
    assert_eq!(vault.appearance(), CalendarAppearance::default());
    assert!(vault.style_records().is_empty());
    assert!(vault.store().calendars(alice).unwrap()[0].visible);

    bad_thickness.collections[0].style.thickness = 8;
    bad_thickness.collections[0].principal = Some(url(BOB_PRINCIPAL));
    assert!(matches!(
        vault.set_appearance(&bad_thickness),
        Err(VaultError::AppearanceTarget)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(vault.appearance(), CalendarAppearance::default());

    bad_thickness.collections[0].principal = Some(url(ALICE_PRINCIPAL));
    bad_thickness.collections[0].href = url(ALICE_WORK).join("gone/").unwrap();
    assert!(matches!(
        vault.set_appearance(&bad_thickness),
        Err(VaultError::AppearanceTarget)
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(bad_thickness.collections[0].href.as_str().contains("gone"));
}

#[cfg(windows)]
#[test]
fn a_changed_principal_drops_the_old_style_and_cannot_inherit_it_back() {
    let dir = TestDir::new("principal-style");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, _key) = seed_alice(&mut vault);
    vault
        .set_appearance(&appearance_change(
            alice,
            ALICE_PRINCIPAL,
            ALICE_MAIN,
            false,
            [1, 2, 3],
            8,
        ))
        .unwrap();
    assert_eq!(vault.style_records().len(), 1);

    // Same login and hrefs, a different owner. Nothing may follow the href.
    let mut other = alice_discovery();
    other.principal = url("https://caldav.yandex.ru/principals/alice-new%40example.test/");
    install_discovery(&mut vault, alice, &other);
    assert!(vault.style_records().is_empty());
    assert_eq!(vault.appearance().gap, 5);
    assert!(vault
        .store()
        .calendars(alice)
        .unwrap()
        .iter()
        .all(|calendar| calendar.visible));

    // Switching the principal back does not resurrect the deleted old style.
    install_discovery(&mut vault, alice, &alice_discovery());
    assert!(vault.style_records().is_empty());
    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert!(reopened.style_records().is_empty());
    assert!(reopened.store().calendars(alice).unwrap().iter().all(|c| c.visible));
}

#[cfg(windows)]
#[test]
fn disconnect_removes_only_that_accounts_styles_and_keeps_the_other_account() {
    let dir = TestDir::new("disconnect-style");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, alice_key) = seed_alice(&mut vault);
    let bob = login(&mut vault, BOB);
    install_discovery(&mut vault, bob, &bob_discovery());
    let bob_key = vault.profile_key(bob).unwrap();
    vault
        .set_appearance(&appearance_change(
            alice,
            ALICE_PRINCIPAL,
            ALICE_MAIN,
            false,
            [1, 2, 3],
            8,
        ))
        .unwrap();
    vault
        .set_appearance(&appearance_change(
            bob,
            BOB_PRINCIPAL,
            BOB_MAIN,
            true,
            [4, 5, 6],
            7,
        ))
        .unwrap();
    assert_eq!(vault.style_records().len(), 2);

    vault.disconnect(&alice_key).unwrap();
    assert_eq!(vault.style_records().len(), 1);
    assert_eq!(vault.style_records()[0].login, bob_key.login());
    assert_eq!(vault.style_records()[0].color, [4, 5, 6]);
    drop(vault);
    let reopened = CalendarVault::open(&path, transport()).unwrap();
    assert_eq!(reopened.style_records().len(), 1);
    assert_eq!(reopened.style_records()[0].login, bob_key.login());
    assert!(reopened.profile_keys() == vec![bob_key]);
}

#[cfg(windows)]
#[test]
fn a_refused_appearance_write_keeps_the_old_appearance_store_and_styles() {
    let dir = TestDir::new("appearance-write-failure");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, _key) = seed_alice(&mut vault);
    let update = appearance_change(alice, ALICE_PRINCIPAL, ALICE_MAIN, false, [9, 9, 9], 8);
    let lock = lock_exclusively(&path);
    let error = vault.set_appearance(&update).unwrap_err();
    assert!(matches!(error, VaultError::Io { .. }), "{error:?}");
    assert_eq!(vault.appearance(), CalendarAppearance::default());
    assert!(vault.style_records().is_empty());
    assert!(vault.store().calendars(alice).unwrap()[0].visible);
    drop(lock);
    vault.set_appearance(&update).unwrap();
    assert_eq!(vault.appearance().gap, 5);
    assert_eq!(vault.style_records().len(), 1);
}

#[cfg(windows)]
#[test]
fn a_malformed_persisted_style_is_an_explicit_error_without_a_rewrite() {
    let dir = TestDir::new("bad-style-envelope");
    let path = dir.vault_path();
    let mut vault = CalendarVault::open(&path, transport()).unwrap();
    let (alice, _key) = seed_alice(&mut vault);
    vault
        .set_appearance(&appearance_change(
            alice,
            ALICE_PRINCIPAL,
            ALICE_MAIN,
            false,
            [1, 2, 3],
            8,
        ))
        .unwrap();
    drop(vault);
    let text = String::from_utf8(read_protected(&path)).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["styles"][0]["thickness"] = serde_json::json!(17);
    write_protected(&path, &serde_json::to_vec(&value).unwrap());
    let before = fs::read(&path).unwrap();
    match CalendarVault::open(&path, transport()) {
        Err(VaultError::Envelope("style thickness")) => {}
        other => panic!("expected style thickness error, got {:?}", other.err()),
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    // The identifier is a static category, never a login or URL.
    let record = CalendarStyleRecord {
        provider: "yandex".to_owned(),
        login: ALICE.to_owned(),
        principal: ALICE_PRINCIPAL.to_owned(),
        href: ALICE_MAIN.to_owned(),
        color: [1, 2, 3],
        thickness: 8,
    };
    let debug = format!("{record:?}");
    assert!(!debug.contains(ALICE));
    assert!(!debug.contains("caldav.yandex.ru"));
}
