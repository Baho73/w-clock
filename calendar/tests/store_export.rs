use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use url::Url;

use w_clock_calendar::{
    CalendarCollection, CalendarError, CalendarEvent, CalendarQueryResult, CalendarStore,
    CalendarWeek, Credentials, HttpRequest, HttpResponse, NaiveDate, ProfileId, Provider,
    RecurrenceId, RefreshCompletion, RetryAfter, StoreError, StoreExport, StoredSnapshot,
    Transport, TransportError, Tz, YandexDiscovery, STORE_EXPORT_VERSION,
};

const ALICE: &str = "alice@example.test";
const BOB: &str = "bob@example.test";
const ALICE_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/alice%40example.test/";
const ALICE_MAIN: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/main/";
const ALICE_WORK: &str = "https://caldav.yandex.ru/calendars/alice%40example.test/work/";

struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        panic!("the in-memory store must not call a transport by itself")
    }
}

#[derive(Default)]
struct Capture {
    requests: Mutex<Vec<HttpRequest>>,
}

impl Transport for Capture {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.requests.lock().unwrap().push(request.clone());
        Err(TransportError::Other)
    }
}

fn store() -> CalendarStore {
    CalendarStore::new(Arc::new(NoTransport))
}

fn creds(email: &str) -> Credentials {
    Credentials::new(email, "application-password").unwrap()
}

fn url(value: &str) -> Url {
    Url::parse(value).unwrap()
}

fn week(year: i32, month: u32, day: u32, zone: &str) -> CalendarWeek {
    CalendarWeek::from_monday(
        NaiveDate::from_ymd_opt(year, month, day).unwrap(),
        zone.parse::<Tz>().unwrap(),
    )
    .unwrap()
}

fn moscow() -> CalendarWeek {
    week(2026, 12, 28, "Europe/Moscow")
}

fn new_york_dst() -> CalendarWeek {
    week(2026, 10, 26, "America/New_York")
}

fn now(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn discovery(
    principal: &str,
    home: &str,
    calendars: &[(&str, Option<&str>)],
) -> YandexDiscovery {
    YandexDiscovery {
        principal: url(principal),
        home_set: url(home),
        calendars: calendars
            .iter()
            .map(|(href, name)| CalendarCollection {
                href: url(href),
                display_name: name.map(str::to_owned),
            })
            .collect(),
    }
}

fn alice_discovery() -> YandexDiscovery {
    discovery(
        ALICE_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[
            (ALICE_MAIN, Some("Main")),
            (ALICE_WORK, Some("Work")),
        ],
    )
}

fn install(store: &mut CalendarStore, profile: ProfileId, discovery: &YandexDiscovery) {
    let ticket = store.begin_discovery(profile, UNIX_EPOCH).unwrap();
    let completion = store
        .complete_discovery(ticket, Ok(discovery.clone()), UNIX_EPOCH)
        .unwrap();
    assert!(matches!(
        completion,
        w_clock_calendar::DiscoveryCompletion::Installed { .. }
    ));
}

fn result(week: &CalendarWeek, titles: &[&str]) -> CalendarQueryResult {
    let start = week.start_utc() + chrono::Duration::hours(9);
    CalendarQueryResult {
        week: *week,
        events: titles
            .iter()
            .enumerate()
            .map(|(index, title)| CalendarEvent {
                uid: format!("uid-{index}"),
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
            .collect(),
    }
}

fn success(store: &mut CalendarStore, profile: ProfileId, href: &str, week: &CalendarWeek, titles: &[&str], at: SystemTime) {
    let ticket = store.begin_refresh(profile, &url(href), week, at).unwrap();
    assert_eq!(
        store.complete(ticket, Ok(result(week, titles)), at).unwrap(),
        RefreshCompletion::Stored { events: titles.len() }
    );
}

fn titles(snapshot: &StoredSnapshot) -> Vec<&str> {
    snapshot.events().iter().map(|event| event.title.as_str()).collect()
}

fn detailed_result(week: &CalendarWeek) -> CalendarQueryResult {
    let monday = week.monday();
    let next_monday = monday.checked_add_days(chrono::Days::new(7)).unwrap();
    let timed = week.start_utc() + chrono::Duration::hours(9);
    CalendarQueryResult {
        week: *week,
        events: vec![
            CalendarEvent {
                uid: "all-day-uid".to_owned(),
                recurrence_id: Some(RecurrenceId::Date(monday)),
                title: "All day title".to_owned(),
                location: Some("All day room".to_owned()),
                start: week.start_utc(),
                end: week.end_utc(),
                all_day: true,
                start_date: Some(monday),
                end_date: Some(next_monday),
                transparent: true,
                tentative: false,
            },
            CalendarEvent {
                uid: "timed-uid".to_owned(),
                recurrence_id: Some(RecurrenceId::DateTime(timed)),
                title: "Timed title".to_owned(),
                location: Some("Timed room".to_owned()),
                start: timed,
                end: timed + chrono::Duration::minutes(45),
                all_day: false,
                start_date: None,
                end_date: None,
                transparent: false,
                tentative: true,
            },
        ],
    }
}

fn same_snapshot(old: &StoredSnapshot, new: &StoredSnapshot, new_profile: ProfileId) {
    assert_eq!(new.key().profile(), new_profile);
    assert_eq!(new.key().provider(), Provider::Yandex);
    assert_eq!(old.key().provider(), new.key().provider());
    assert_eq!(old.key().principal(), new.key().principal());
    assert_eq!(old.key().href(), new.key().href());
    assert_eq!(old.key().week(), new.key().week());
    assert_eq!(old.events(), new.events());
    assert_eq!(old.fetched_at(), new.fetched_at());
}

#[test]
fn export_import_roundtrip_preserves_state_rebinds_profile_and_drops_tickets() {
    let captured = Arc::new(Capture::default());
    let mut store = CalendarStore::new(captured.clone());
    let alice = store.login(creds(ALICE));
    let bob = store.login(creds(BOB));
    install(&mut store, alice, &alice_discovery());
    install(&mut store, bob, &alice_discovery());

    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(alice, &main, true).unwrap();
    store.set_selected(alice, &work, true).unwrap();
    store.set_visible(alice, &main, false).unwrap();
    store.set_selected(bob, &main, true).unwrap();

    let w = new_york_dst();
    let fetched = UNIX_EPOCH + Duration::new(1_800_000_000, 123_456_789);
    let ticket = store.begin_refresh(alice, &main, &w, fetched).unwrap();
    assert_eq!(
        store.complete(ticket, Ok(detailed_result(&w)), fetched).unwrap(),
        RefreshCompletion::Stored { events: 2 }
    );
    success(&mut store, alice, ALICE_WORK, &w, &["Work"], fetched + Duration::from_secs(1));

    let temporary = CalendarError::Transport(TransportError::Timeout);
    let ticket = store
        .begin_refresh(alice, &main, &w, fetched + Duration::from_secs(2))
        .unwrap();
    assert_eq!(
        store
            .complete(ticket, Err(temporary.clone()), fetched + Duration::from_secs(2))
            .unwrap(),
        RefreshCompletion::Failed { error: temporary.clone() }
    );
    success(&mut store, bob, ALICE_MAIN, &w, &["Bob"], fetched);

    // The export must not carry either of these live capabilities.
    let old_refresh = store
        .begin_refresh(alice, &main, &w, fetched + Duration::from_secs(3))
        .unwrap();
    let old_discovery = store.begin_discovery(alice, fetched + Duration::from_secs(3)).unwrap();

    // Capture the Authorization header produced by the old credentials.
    let before_client = captured.requests.lock().unwrap().len();
    assert!(store.client(alice).unwrap().discover().is_err());
    let old_auth = {
        let requests = captured.requests.lock().unwrap();
        requests[before_client].header("authorization").unwrap().to_owned()
    };

    let export = store.export_state();
    assert_eq!(export.version(), STORE_EXPORT_VERSION);
    let bytes = export.to_bytes();
    let decoded = StoreExport::from_bytes(&bytes).unwrap();
    let mut restored = CalendarStore::import_state(captured.clone(), decoded).unwrap();

    assert_eq!(restored.profiles().len(), 2);
    let new_alice = restored.profiles()[0];
    let new_bob = restored.profiles()[1];
    // Profile ids are assigned again in list order rather than read from state.
    assert_eq!((new_alice.get(), new_bob.get()), (1, 2));

    for (old, new) in [(alice, new_alice), (bob, new_bob)] {
        assert_eq!(restored.is_authorized(new), store.is_authorized(old));
        assert_eq!(restored.week(new), store.week(old));
        assert_eq!(restored.retry_until(new), store.retry_until(old));
        assert_eq!(restored.calendars(new).unwrap(), store.calendars(old).unwrap());
    }
    assert_eq!(restored.week(new_alice), Ok(Some(w)));
    assert_eq!(store.calendars(alice).unwrap()[0].last_error, Some(temporary));
    assert_eq!(restored.calendars(new_alice).unwrap()[0].last_error, Some(CalendarError::Transport(TransportError::Timeout)));

    for (old, new) in [
        (store.snapshot(alice, &main, &w).unwrap(), restored.snapshot(new_alice, &main, &w).unwrap()),
        (store.snapshot(alice, &work, &w).unwrap(), restored.snapshot(new_alice, &work, &w).unwrap()),
        (store.snapshot(bob, &main, &w).unwrap(), restored.snapshot(new_bob, &main, &w).unwrap()),
    ] {
        same_snapshot(old, new, if new.key().profile() == new_alice { new_alice } else { new_bob });
    }
    assert_eq!(restored.calendars(new_alice).unwrap()[0].selected, true);
    assert_eq!(restored.calendars(new_alice).unwrap()[0].visible, false);

    // The exported state re-serializes to exactly the same canonical bytes.
    assert_eq!(restored.export_state().to_bytes(), bytes);

    // Credentials are restored for a client, without a login call.
    let before_restored_client = captured.requests.lock().unwrap().len();
    assert!(restored.client(new_alice).unwrap().discover().is_err());
    let new_auth = {
        let requests = captured.requests.lock().unwrap();
        requests[before_restored_client].header("authorization").unwrap().to_owned()
    };
    assert_eq!(new_auth, old_auth);

    // Old tickets (even one whose numeric profile happens to exist again) are
    // rejected by the new store identity, and change nothing.
    assert_eq!(
        restored
            .complete(old_refresh, Ok(result(&w, &["Late"])), fetched + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(
        restored
            .complete_discovery(old_discovery, Ok(alice_discovery()), fetched + Duration::from_secs(4))
            .unwrap_err(),
        StoreError::StaleTicket
    );
    assert_eq!(titles(restored.snapshot(new_alice, &main, &w).unwrap()), vec!["All day title", "Timed title"]);

    // The imported store works normally with new tickets.
    let ticket = restored
        .begin_refresh(new_alice, &main, &w, fetched + Duration::from_secs(5))
        .unwrap();
    assert_eq!(
        restored
            .complete(ticket, Ok(result(&w, &["Fresh"])), fetched + Duration::from_secs(5))
            .unwrap(),
        RefreshCompletion::Stored { events: 1 }
    );
    assert_eq!(titles(restored.snapshot(new_alice, &main, &w).unwrap()), vec!["Fresh"]);
}

#[test]
fn import_assigns_profile_ids_from_order_not_from_old_numbers() {
    let mut store = store();
    let alice = store.login(creds(ALICE));
    let bob = store.login(creds(BOB));
    store.logout(alice);
    let carol = store.login(creds("carol@example.test"));
    assert_eq!(bob.get(), 2);
    assert_eq!(carol.get(), 3);
    assert_eq!(store.profiles(), vec![bob, carol]);

    // A ticket for Bob has numeric profile 2, which in the imported store will
    // belong to Carol. It must still be stale because the store is new.
    let old_ticket = store.begin_discovery(bob, UNIX_EPOCH).unwrap();
    let export = store.export_state();
    let mut restored = CalendarStore::import_state(
        Arc::new(NoTransport),
        StoreExport::from_bytes(&export.to_bytes()).unwrap(),
    )
    .unwrap();

    assert_eq!(
        restored.profiles().iter().map(|profile| profile.get()).collect::<Vec<_>>(),
        vec![1, 2]
    );
    let new_bob = restored.profiles()[0];
    let new_carol = restored.profiles()[1];
    assert_eq!(restored.is_authorized(new_bob), Ok(true));
    assert_eq!(restored.is_authorized(new_carol), Ok(true));

    assert_eq!(
        restored
            .complete_discovery(old_ticket, Ok(alice_discovery()), UNIX_EPOCH)
            .unwrap_err(),
        StoreError::StaleTicket
    );
    // New issued tickets use the freshly assigned ids.
    assert!(restored.begin_discovery(new_bob, UNIX_EPOCH).is_ok());
    assert!(restored.begin_refresh(new_bob, &url(ALICE_MAIN), &moscow(), now(1)).is_err());

    // Identity is still the normalized login, not the numeric id.
    assert_eq!(restored.login(creds(BOB)), new_bob);
    assert_eq!(restored.login(creds("carol@example.test")), new_carol);
    assert_eq!(restored.profiles(), vec![new_bob, new_carol]);
}

#[test]
fn snapshot_owner_login_blocks_transplant_between_profiles_with_same_principal_and_href() {
    let mut store = store();
    let alice = store.login(creds(ALICE));
    let bob = store.login(creds(BOB));
    // Same principal and href in both profiles: only the login differs.
    install(&mut store, alice, &alice_discovery());
    install(&mut store, bob, &alice_discovery());
    let main = url(ALICE_MAIN);
    let w = moscow();
    store.set_selected(alice, &main, true).unwrap();
    store.set_selected(bob, &main, true).unwrap();
    success(&mut store, alice, ALICE_MAIN, &w, &["Alice"], now(1));
    success(&mut store, bob, ALICE_MAIN, &w, &["Bob"], now(1));

    let bytes = store.export_state().to_bytes();
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["profiles"][0]["login"], json!(ALICE));
    assert_eq!(value["profiles"][1]["login"], json!(BOB));
    assert_eq!(
        value["profiles"][0]["collections"][0]["snapshot"]["login"],
        json!(ALICE)
    );
    assert_eq!(
        value["profiles"][1]["collections"][0]["snapshot"]["login"],
        json!(BOB)
    );

    // The principal, href, week and event shape all match, but the snapshot
    // still belongs to another normalized login and must not be accepted.
    let alice_snapshot = value["profiles"][0]["collections"][0]["snapshot"].clone();
    value["profiles"][1]["collections"][0]["snapshot"] = alice_snapshot;
    let error = StoreExport::from_bytes(&serde_json::to_vec(&value).unwrap()).unwrap_err();
    assert_eq!(error, StoreError::InvalidState("snapshot login"));

    // The untouched two-owner export still imports, each with its own data.
    let restored = CalendarStore::import_state(
        Arc::new(NoTransport),
        StoreExport::from_bytes(&bytes).unwrap(),
    )
    .unwrap();
    let restored_alice = restored.profiles()[0];
    let restored_bob = restored.profiles()[1];
    assert_eq!(
        titles(restored.snapshot(restored_alice, &main, &w).unwrap()),
        vec!["Alice"]
    );
    assert_eq!(
        titles(restored.snapshot(restored_bob, &main, &w).unwrap()),
        vec!["Bob"]
    );
}

#[test]
fn restored_store_keeps_401_403_and_retry_after_deadlines() {
    let mut store = store();
    let alice = store.login(creds(ALICE));
    let bob = store.login(creds(BOB));
    install(&mut store, alice, &alice_discovery());
    install(&mut store, bob, &alice_discovery());
    let main = url(ALICE_MAIN);
    let work = url(ALICE_WORK);
    store.set_selected(alice, &main, true).unwrap();
    store.set_selected(alice, &work, true).unwrap();
    store.set_selected(bob, &main, true).unwrap();

    let w = moscow();
    let t = now(200_000);
    success(&mut store, alice, ALICE_MAIN, &w, &["Keep"], t);
    success(&mut store, alice, ALICE_WORK, &w, &["Work"], t);
    success(&mut store, bob, ALICE_MAIN, &w, &["Bob"], t);

    let ticket = store
        .begin_refresh(alice, &work, &w, t + Duration::from_secs(1))
        .unwrap();
    store
        .complete(ticket, Err(CalendarError::Forbidden), t + Duration::from_secs(2))
        .unwrap();

    let rate_error = CalendarError::RateLimited {
        status: 429,
        retry_after: Some(RetryAfter::Seconds(120)),
    };
    let ticket = store
        .begin_refresh(alice, &main, &w, t + Duration::from_secs(3))
        .unwrap();
    store.complete(ticket, Err(rate_error.clone()), t + Duration::from_secs(3)).unwrap();
    let deadline = t + Duration::from_secs(123);
    assert_eq!(store.retry_until(alice), Some(deadline));

    let ticket = store
        .begin_refresh(bob, &main, &w, t + Duration::from_secs(1))
        .unwrap();
    store
        .complete(ticket, Err(CalendarError::Unauthorized), t + Duration::from_secs(2))
        .unwrap();
    assert_eq!(store.is_authorized(bob), Ok(false));
    assert!(store.snapshot(bob, &main, &w).is_none());

    let restored_bytes = store.export_state().to_bytes();
    let mut restored = CalendarStore::import_state(
        Arc::new(NoTransport),
        StoreExport::from_bytes(&restored_bytes).unwrap(),
    )
    .unwrap();
    let new_alice = restored.profiles()[0];
    let new_bob = restored.profiles()[1];

    assert_eq!(restored.is_authorized(new_alice), Ok(true));
    assert_eq!(restored.is_authorized(new_bob), Ok(false));
    assert_eq!(restored.retry_until(new_alice), Some(deadline));
    assert_eq!(restored.retry_until(new_bob), None);
    assert_eq!(restored.calendars(new_alice).unwrap(), store.calendars(alice).unwrap());
    assert_eq!(restored.calendars(new_bob).unwrap_err(), StoreError::Unauthorized);

    // 403 stays on its collection only; the sibling snapshot is still visible.
    let list = restored.calendars(new_alice).unwrap();
    assert!(list[1].forbidden);
    assert!(!list[0].forbidden);
    assert!(restored.snapshot(new_alice, &work, &w).is_none());
    assert_eq!(titles(restored.snapshot(new_alice, &main, &w).unwrap()), vec!["Keep"]);
    assert_eq!(restored.calendars(new_alice).unwrap()[0].last_error, Some(rate_error));

    // The stored Retry-After gate applies to both request kinds and cannot be
    // bypassed by a restore or a new ticket.
    let blocked = restored
        .begin_refresh(new_alice, &main, &w, deadline - Duration::from_secs(1))
        .unwrap_err();
    assert_eq!(
        blocked,
        StoreError::RateLimited {
            status: 429,
            retry_after: Some(RetryAfter::DateTime(deadline)),
        }
    );
    assert_eq!(
        restored
            .begin_discovery(new_alice, deadline - Duration::from_secs(1))
            .unwrap_err(),
        StoreError::RateLimited {
            status: 429,
            retry_after: Some(RetryAfter::DateTime(deadline)),
        }
    );

    // At the deadline the gate opens; the 403 collection is independently
    // recoverable through a successful refresh.
    let ticket = restored.begin_refresh(new_alice, &main, &w, deadline).unwrap();
    assert_eq!(
        restored
            .complete(ticket, Ok(result(&w, &["Recovered"])), deadline)
            .unwrap(),
        RefreshCompletion::Stored { events: 1 }
    );
    assert_eq!(restored.retry_until(new_alice), None);
    assert_eq!(restored.calendars(new_alice).unwrap()[0].last_error, None);

    // A temporary error after the 403 keeps forbidden=true and replaces the
    // error. That allowed state must survive an export/import pair.
    let ticket = restored.begin_refresh(new_alice, &work, &w, deadline).unwrap();
    let temporary = CalendarError::Transport(TransportError::Timeout);
    assert_eq!(
        restored.complete(ticket, Err(temporary.clone()), deadline).unwrap(),
        RefreshCompletion::Failed { error: temporary.clone() }
    );
    let list = restored.calendars(new_alice).unwrap();
    assert!(list[1].forbidden);
    assert_eq!(list[1].last_error, Some(temporary));
    assert!(restored.snapshot(new_alice, &work, &w).is_none());

    let mut after_temporary = CalendarStore::import_state(
        Arc::new(NoTransport),
        StoreExport::from_bytes(&restored.export_state().to_bytes()).unwrap(),
    )
    .unwrap();
    let after_temporary_alice = after_temporary.profiles()[0];
    assert_eq!(
        after_temporary.calendars(after_temporary_alice).unwrap(),
        restored.calendars(new_alice).unwrap()
    );
    let ticket = after_temporary
        .begin_refresh(after_temporary_alice, &work, &w, deadline)
        .unwrap();
    assert_eq!(
        after_temporary
            .complete(ticket, Ok(result(&w, &["Work recovered"])), deadline)
            .unwrap(),
        RefreshCompletion::Stored { events: 1 }
    );
    let list = after_temporary.calendars(after_temporary_alice).unwrap();
    assert!(!list[1].forbidden);
    assert_eq!(list[1].last_error, None);
    assert_eq!(
        titles(after_temporary.snapshot(after_temporary_alice, &work, &w).unwrap()),
        vec!["Work recovered"]
    );
    restored = after_temporary;

    // Import did not log the 401 account in; only an explicit login can.
    assert_eq!(
        restored
            .begin_refresh(new_bob, &main, &w, deadline)
            .unwrap_err(),
        StoreError::Unauthorized
    );
    assert_eq!(restored.begin_discovery(new_bob, deadline).unwrap_err(), StoreError::Unauthorized);
    assert_eq!(restored.client(new_bob).unwrap_err(), StoreError::Unauthorized);
    assert!(restored.snapshot(new_bob, &main, &w).is_none());

    assert_eq!(restored.login(creds(BOB)), new_bob);
    assert_eq!(restored.is_authorized(new_bob), Ok(true));
    // The old snapshot was deleted by the 401 and a login does not bring it back.
    assert!(restored.snapshot(new_bob, &main, &w).is_none());
    assert_eq!(
        restored.calendars(new_bob).unwrap()[0].last_error,
        Some(CalendarError::Unauthorized)
    );

    // This is the allowed post-401 re-login state: authorized again, the old
    // error retained, no snapshot. It must survive an export/import pair.
    let relogged = CalendarStore::import_state(
        Arc::new(NoTransport),
        StoreExport::from_bytes(&restored.export_state().to_bytes()).unwrap(),
    )
    .unwrap();
    let relogged_bob = relogged.profiles()[1];
    assert_eq!(relogged.is_authorized(relogged_bob), Ok(true));
    assert_eq!(
        relogged.calendars(relogged_bob).unwrap()[0].last_error,
        Some(CalendarError::Unauthorized)
    );
    assert!(relogged.snapshot(relogged_bob, &main, &w).is_none());
    restored = relogged;

    let ticket = restored.begin_refresh(new_bob, &main, &w, deadline).unwrap();
    assert_eq!(
        restored
            .complete(ticket, Ok(result(&w, &["After login"])), deadline)
            .unwrap(),
        RefreshCompletion::Stored { events: 1 }
    );
    assert_eq!(titles(restored.snapshot(new_bob, &main, &w).unwrap()), vec!["After login"]);
}

const SECRET_LOGIN: &str = "secret.calendar@example.test";
const SECRET_PASSWORD: &str = "SECRET-APP-PASSWORD-7f1";
const SECRET_PRINCIPAL: &str = "https://caldav.yandex.ru/principals/secret-principal-part/";
const SECRET_HREF: &str = "https://caldav.yandex.ru/calendars/secret-href-part/";
const SECRET_DISPLAY: &str = "SECRET-DISPLAY-NAME";
const SECRET_UID: &str = "SECRET-EVENT-UID";
const SECRET_TITLE: &str = "SECRET-EVENT-TITLE";
const SECRET_LOCATION: &str = "SECRET-EVENT-LOCATION";
const SECRET_LABEL: &str = "SECRET-ERROR-LABEL";

fn corruption_fixture() -> Vec<u8> {
    let mut store = store();
    let profile =
        store.login(Credentials::new(SECRET_LOGIN, SECRET_PASSWORD).unwrap());
    let bob = store.login(creds(BOB));
    let discovered = discovery(
        SECRET_PRINCIPAL,
        "https://caldav.yandex.ru/calendars/",
        &[(SECRET_HREF, Some(SECRET_DISPLAY))],
    );
    install(&mut store, profile, &discovered);
    store.set_selected(profile, &url(SECRET_HREF), true).unwrap();
    store.set_visible(profile, &url(SECRET_HREF), false).unwrap();

    let w = moscow();
    let start = w.start_utc() + chrono::Duration::hours(9);
    let event = CalendarEvent {
        uid: SECRET_UID.to_owned(),
        recurrence_id: None,
        title: SECRET_TITLE.to_owned(),
        location: Some(SECRET_LOCATION.to_owned()),
        start,
        end: start + chrono::Duration::hours(1),
        all_day: false,
        start_date: None,
        end_date: None,
        transparent: false,
        tentative: false,
    };
    let ticket = store.begin_refresh(profile, &url(SECRET_HREF), &w, now(777)).unwrap();
    store
        .complete(ticket, Ok(CalendarQueryResult { week: w, events: vec![event] }), now(778))
        .unwrap();
    assert!(store.is_authorized(bob).unwrap());
    store.export_state().to_bytes()
}

fn reject(base: &Value, edit: impl FnOnce(&mut Value)) -> StoreError {
    let mut value = base.clone();
    edit(&mut value);
    let bytes = serde_json::to_vec(&value).unwrap();
    match StoreExport::from_bytes(&bytes) {
        Ok(_) => panic!("a corrupted export was accepted"),
        Err(error) => error,
    }
}

fn assert_error_hides(error: &StoreError, secrets: &[&str]) {
    for text in [format!("{error}"), format!("{error:?}")] {
        for secret in secrets {
            assert!(!text.contains(secret), "error leaked fixture data: {text}");
        }
    }
}

#[test]
fn corrupt_or_inconsistent_exports_are_rejected_without_echoing_secrets() {
    let bytes = corruption_fixture();
    let text = String::from_utf8_lossy(&bytes);
    let secrets = [
        SECRET_LOGIN,
        SECRET_PASSWORD,
        SECRET_PRINCIPAL,
        SECRET_HREF,
        SECRET_DISPLAY,
        SECRET_UID,
        SECRET_TITLE,
        SECRET_LOCATION,
        SECRET_LABEL,
        "Europe/Moscow",
    ];
    for secret in secrets {
        if secret == SECRET_LABEL {
            continue;
        }
        assert!(text.contains(secret), "fixture must actually contain {secret}");
    }

    let export = StoreExport::from_bytes(&bytes).unwrap();
    assert_eq!(export.version(), STORE_EXPORT_VERSION);
    let rendered = format!("{export:?}");
    assert!(rendered.contains("StoreExport"));
    for secret in secrets {
        assert!(!rendered.contains(secret), "StoreExport Debug leaked fixture data");
    }

    let base: Value = serde_json::from_slice(&bytes).unwrap();
    let mut bad_errors = Vec::new();

    // Version and malformed input.
    let mut wrong_version = base.clone();
    wrong_version["version"] = json!(STORE_EXPORT_VERSION + 1);
    assert_eq!(
        StoreExport::from_bytes(&serde_json::to_vec(&wrong_version).unwrap()).unwrap_err(),
        StoreError::UnsupportedStateVersion(STORE_EXPORT_VERSION + 1)
    );
    bad_errors.push(StoreExport::from_bytes(br#"{"version":1"#).unwrap_err());

    // Envelope and identity binding.
    bad_errors.push(reject(&base, |value| {
        value["unexpected"] = json!(true);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["provider"] = json!("google");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["login"] = json!(SECRET_LOGIN.to_uppercase());
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["principal"] = json!("https://evil.test/principal/");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["href"] =
            json!("https://caldav.yandex.ru/calendars/other/");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["provider"] = json!("google");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["principal"] =
            json!("https://caldav.yandex.ru/principals/other-principal/");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["href"] =
            json!("https://caldav.yandex.ru/calendars/other/");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["login"] = json!(BOB);
    }));

    // Week shape and exact UTC bounds.
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["week"]["monday"] =
            json!("2026-12-29");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["week"]["timezone"] =
            json!("Not/AZone");
    }));
    let start_secs = base["profiles"][0]["collections"][0]["snapshot"]["week"]["start_utc"]["secs"]
        .as_i64()
        .unwrap();
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["week"]["start_utc"]["secs"] =
            json!(start_secs + 1);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["week"] = json!({
            "monday": "2026-12-28",
            "timezone": "Europe/Moscow",
            "start_utc": {"secs": start_secs + 1, "nanos": 0},
            "end_utc": {"secs": start_secs + 604801, "nanos": 0}
        });
    }));

    // Event boundaries and all-day consistency.
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["events"][0]["end"] =
            value["profiles"][0]["collections"][0]["snapshot"]["events"][0]["start"].clone();
    }));
    let event_start_secs = base["profiles"][0]["collections"][0]["snapshot"]["events"][0]["start"]
        ["secs"]
        .as_i64()
        .unwrap();
    bad_errors.push(reject(&base, |value| {
        for edge in ["start", "end"] {
            value["profiles"][0]["collections"][0]["snapshot"]["events"][0][edge]["secs"] =
                json!(event_start_secs + 21 * 24 * 3600);
        }
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["events"][0]["all_day"] =
            json!(true);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["events"][0]["uid"] = json!("");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"]["fetched_at"]["nanos"] =
            json!(1_000_000_000u64);
    }));

    // Rights and deadlines.
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["authorized"] = json!(false);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["authorized"] = json!(false);
        value["profiles"][0]["retry_status"] = json!(429);
        value["profiles"][0]["retry_until"] =
            value["profiles"][0]["collections"][0]["snapshot"]["week"]["start_utc"].clone();
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["selected"] = json!(false);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["forbidden"] = json!(true);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"] = Value::Null;
        value["profiles"][0]["collections"][0]["forbidden"] = json!(true);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["last_error"] = json!("unauthorized");
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["last_error"] = json!("forbidden");
        value["profiles"][0]["collections"][0]["forbidden"] = json!(true);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["snapshot"] = Value::Null;
        value["profiles"][0]["collections"][0]["last_error"] = json!("forbidden");
    }));
    let reset = base["profiles"][0]["collections"][0]["snapshot"]["week"]["start_utc"].clone();
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["retry_until"] = reset.clone();
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["retry_status"] = json!(429);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["retry_until"] =
            value["profiles"][0]["collections"][0]["snapshot"]["week"]["start_utc"].clone();
        value["profiles"][0]["retry_status"] = json!(418);
    }));

    // Duplicate identity, duplicate collection and an unknown error label.
    bad_errors.push(reject(&base, |value| {
        let login = value["profiles"][0]["login"].clone();
        let username = value["profiles"][0]["credentials"]["username"].clone();
        value["profiles"][1]["login"] = login;
        value["profiles"][1]["credentials"]["username"] = username;
    }));
    bad_errors.push(reject(&base, |value| {
        let duplicate = value["profiles"][0]["collections"][0].clone();
        value["profiles"][0]["collections"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
    }));
    bad_errors.push(reject(&base, |value| {
        value["profiles"][0]["collections"][0]["last_error"] =
            json!({"invalid_calendar": SECRET_LABEL});
    }));

    assert_eq!(bad_errors.len(), 33);
    for error in &bad_errors {
        assert_error_hides(error, &secrets);
        assert!(!matches!(error, StoreError::UnsupportedStateVersion(_)));
    }
}
