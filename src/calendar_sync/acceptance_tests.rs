//! T-008 Windows acceptance: two Google accounts, one Yandex account and two
//! local schedule rings in ONE real Coordinator -> projection -> Paper frame.
//! Fixtures only: a temporary DPAPI vault, scripted transports and a manual
//! clock. No network, real accounts or --demo resources are touched.
//! Tests write deterministic full frames to target/acceptance/google-*.png.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use w_clock::schedule::ScheduleList;
use w_clock::storage::{Storage, STATE_FILE_NAME};
use w_clock_calendar::ProfileId;

use super::coordinator::*;
use super::coordinator_tests as yandex;
use super::google_coordinator_tests as google;
use super::google_store::GoogleAuthState;
use super::projection::CalendarProjection;
use super::tooltip::{build_tooltip, target_at_physical, TooltipCountdownKind, TooltipNow};
use super::zone::{WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable};
use super::{
    next_appearance_request, CalendarAppearance, CalendarAppearanceDraft, CalendarStyle,
    CalendarVault, WeekdaysPlacement, VAULT_FILE_NAME,
};
use crate::google::{
    GoogleAccessRole, GoogleCalendar, GoogleCalendarError, GoogleHttpError,
};
use crate::paper;

const LOCAL_LAYERS: usize = 2;
const MIXED_GAP: u8 = 3;

const GOOGLE_ONE_SUB: &str = "fixture-google-sub-one-71c";
const GOOGLE_TWO_SUB: &str = "fixture-google-sub-two-71c";
const GOOGLE_ONE_CAL: &str = "fixture-google-cal-one-71c";
const GOOGLE_TWO_CAL: &str = "fixture-google-cal-two-71c";
const GOOGLE_ONE_NAME: &str = "Google One Work";
const GOOGLE_TWO_NAME: &str = "Google Two Home";
const YANDEX_TITLE: &str = "Yandex release";
const GOOGLE_ONE_TITLES: [&str; 2] = ["G1 Architecture", "G1 Planning"];
const GOOGLE_TWO_TITLE: &str = "G2 Supply";

const ACCESS_ONE: &str = "fixture-access-one-71c";
const REFRESH_ONE: &str = "fixture-refresh-one-71c";
const ACCESS_TWO: &str = "fixture-access-two-71c";
const REFRESH_TWO: &str = "fixture-refresh-two-71c";
const ACCESS_ONE_RENEWED: &str = "fixture-access-one-renewed-71c";
const REFRESH_ONE_RENEWED: &str = "fixture-refresh-one-renewed-71c";

const YANDEX_COLOR: [u8; 3] = [22, 163, 74];
const YANDEX_THICKNESS: u8 = 5;
const GOOGLE_ONE_COLOR: [u8; 3] = [37, 99, 235];
const GOOGLE_ONE_THICKNESS: u8 = 6;
const GOOGLE_TWO_COLOR: [u8; 3] = [219, 39, 119];
const GOOGLE_TWO_THICKNESS: u8 = 3;

static NEXT_ACCEPTANCE_DIR: AtomicU64 = AtomicU64::new(0);

struct AcceptanceDir {
    path: PathBuf,
}

impl AcceptanceDir {
    fn new(label: &str) -> Self {
        let id = NEXT_ACCEPTANCE_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "w-clock-t008-google-{}-{label}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for AcceptanceDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct AcceptanceProbe;

impl WindowsTimeZoneProbe for AcceptanceProbe {
    fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> {
        Ok(WindowsZoneKey::new("Russian Standard Time", false))
    }

    fn offset_minutes_at(&self, _utc_minute: i64) -> Option<i32> {
        Some(180)
    }
}

fn acceptance_source() -> crate::tests::UtcSource {
    crate::tests::UtcSource {
        local: crate::tests::local(2026, 12, 28, 12, 30, 45, 0),
        utc: crate::tests::schedule_utc_minute(2026, 12, 28, 9, 30),
    }
}

fn google_event(id: &str, title: &str) -> GoogleDatedInstance {
    let mut event = google::event(id, title);
    // All three provider fixtures overlap 12:00-13:00 MSK: 09:00-10:00Z.
    event.time = GoogleInstanceTime::Utc {
        start: Utc.with_ymd_and_hms(2026, 12, 28, 9, 0, 0).unwrap(),
        end: Utc.with_ymd_and_hms(2026, 12, 28, 10, 0, 0).unwrap(),
    };
    event
}

fn google_calendar(id: &str, name: &str) -> GoogleCalendar {
    GoogleCalendar {
        display_name: Some(name.to_owned()),
        ..google::calendar(id, GoogleAccessRole::Owner)
    }
}

struct Mixed {
    _dir: AcceptanceDir,
    storage: Storage,
    local_list: ScheduleList,
    vault_path: PathBuf,
    schedule_path: PathBuf,
    schedule_bytes: Vec<u8>,
    yandex: Arc<yandex::FakeDav>,
    google: Arc<google::FakeGoogle>,
    clock: Arc<google::ManualClock>,
    signal: Arc<google::Signal>,
    coordinator: CalendarCoordinator,
    alice: ProfileId,
    view: Arc<CalendarView>,
}

/// One temp DPAPI vault, one FakeDav Yandex transport and one FakeGoogle with
/// two independent verified subjects. The result is ready for projection.
fn setup_mixed(label: &str) -> Mixed {
    let dir = AcceptanceDir::new(label);
    let vault_path = dir.path.join(VAULT_FILE_NAME);
    let schedules_dir = dir.path.join("schedules");
    let storage = Storage::in_dir(&schedules_dir);
    let local_list = crate::tests::deepseek_list(LOCAL_LAYERS);
    storage.save(&local_list).unwrap();
    let schedule_path = schedules_dir.join(STATE_FILE_NAME);
    let schedule_bytes = fs::read(&schedule_path).unwrap();

    let yandex = yandex::FakeDav::new();
    yandex.set_events(yandex::ALICE_MAIN, &[YANDEX_TITLE]);

    let google = google::FakeGoogle::new();
    google.set_calendars(vec![
        google_calendar(GOOGLE_ONE_CAL, GOOGLE_ONE_NAME),
        google_calendar(GOOGLE_TWO_CAL, GOOGLE_TWO_NAME),
    ]);
    google.set_events(
        GOOGLE_ONE_CAL,
        vec![
            google_event("g1-a", GOOGLE_ONE_TITLES[0]),
            google_event("g1-b", GOOGLE_ONE_TITLES[1]),
        ],
    );
    google.set_events(GOOGLE_TWO_CAL, vec![google_event("g2-a", GOOGLE_TWO_TITLE)]);

    let clock = google::ManualClock::new(google::t0());
    let signal = google::Signal::new();
    let notify_signal = signal.clone();
    let notify: ViewNotify = Arc::new(move |version| notify_signal.notify(version));
    let coordinator = CalendarCoordinator::start_with(
        CalendarVault::open(&vault_path, yandex.clone()).unwrap(),
        CoordinatorConfig {
            clock: clock.clone(),
            notify: Some(notify),
            google: Some(google.clone()),
        },
    );
    coordinator.set_zone(Some(google::current_zone())).unwrap();

    coordinator.login(yandex::creds(yandex::ALICE)).unwrap();
    let found = google::wait_for(&coordinator, &signal, "mixed: Yandex discovered", |view| {
        view.profiles.iter().any(|profile| {
            profile.key.login() == yandex::ALICE
                && profile.profile.is_some()
                && profile.collections.len() == 2
        })
    });
    let alice = found
        .profiles
        .iter()
        .find(|profile| profile.key.login() == yandex::ALICE)
        .and_then(|profile| profile.profile)
        .expect("Alice profile id");
    coordinator
        .set_selected(alice, yandex::url(yandex::ALICE_MAIN), true)
        .unwrap();
    google::wait_for(&coordinator, &signal, "mixed: Yandex ready", |view| {
        view.profile(alice).is_some_and(|profile| {
            profile
                .collection(&yandex::url(yandex::ALICE_MAIN))
                .is_some_and(|collection| collection.status == CollectionStatus::Ready)
        })
    });

    for (sub, access, refresh, calendar, name) in [
        (GOOGLE_ONE_SUB, ACCESS_ONE, REFRESH_ONE, GOOGLE_ONE_CAL, GOOGLE_ONE_NAME),
        (GOOGLE_TWO_SUB, ACCESS_TWO, REFRESH_TWO, GOOGLE_TWO_CAL, GOOGLE_TWO_NAME),
    ] {
        coordinator
            .google_connect(google::tokens(sub, access, Some(refresh)))
            .unwrap();
        google::wait_for(
            &coordinator,
            &signal,
            "mixed: Google listed",
            |view| {
                view.google_account(&google::account(sub)).is_some_and(|account| {
                    account.calendars.len() == 2
                        && account.calendars.iter().filter(|c| c.calendar_id.as_str() == calendar).count() == 1
                })
            },
        );
        coordinator
            .google_set_selected(
                google::gtarget(&coordinator.view(), sub, calendar),
                true,
            )
            .unwrap();
        google::wait_for(&coordinator, &signal, "mixed: Google ready", |view| {
            google::gcal(view, sub, calendar).status == CollectionStatus::Ready
                && !google::gcal(view, sub, calendar).instances.is_empty()
        });
        assert!(google::gcal(&coordinator.view(), sub, calendar).display_name.as_deref() == Some(name));
    }

    let view = google::wait_for(&coordinator, &signal, "mixed: all five rings", |view| {
        view.visible_google_calendars().len() == 2
            && view.visible_calendar_collections().len() == 1
            && view.visible_calendar_collections()[0].1.status == CollectionStatus::Ready
            && view.google_accounts.iter().all(|account| !account.in_flight)
    });

    Mixed {
        _dir: dir,
        storage,
        local_list,
        vault_path,
        schedule_path,
        schedule_bytes,
        yandex,
        google,
        clock,
        signal,
        coordinator,
        alice,
        view,
    }
}

fn apply_mixed_styles(
    coordinator: &CalendarCoordinator,
    signal: &google::Signal,
    view: &CalendarView,
    alice: ProfileId,
) -> Arc<CalendarView> {
    let mut draft = CalendarAppearanceDraft::from_view(view);
    draft.appearance = CalendarAppearance {
        gap: MIXED_GAP,
        weekdays: WeekdaysPlacement::Inside,
    };
    {
        let profile = view.profile(alice).expect("Yandex profile");
        let collection = profile
            .collection(&yandex::url(yandex::ALICE_MAIN))
            .expect("Yandex main");
        draft
            .row_mut(profile, collection)
            .expect("Yandex draft row")
            .style = CalendarStyle::new(YANDEX_COLOR, YANDEX_THICKNESS);
    }
    for (sub, calendar, color, thickness) in [
        (GOOGLE_ONE_SUB, GOOGLE_ONE_CAL, GOOGLE_ONE_COLOR, GOOGLE_ONE_THICKNESS),
        (GOOGLE_TWO_SUB, GOOGLE_TWO_CAL, GOOGLE_TWO_COLOR, GOOGLE_TWO_THICKNESS),
    ] {
        let account_key = google::account(sub);
        let account = view.google_account(&account_key).expect("Google account");
        let entry = account
            .calendars
            .iter()
            .find(|entry| entry.calendar_id.as_str() == calendar)
            .expect("Google calendar");
        draft
            .google_row_mut(account, entry)
            .expect("Google draft row")
            .style = CalendarStyle::new(color, thickness);
    }
    let mut update = draft.build_update(view);
    assert_eq!(update.collections.len(), 1, "one changed Yandex collection");
    assert_eq!(update.google_collections.len(), 2, "both Google calendars changed");
    assert_eq!(update.appearance.gap, MIXED_GAP);
    update.request = next_appearance_request();
    coordinator.set_appearance(update.clone()).unwrap();
    let after = google::wait_for(coordinator, signal, "mixed styles saved", |next| {
        next.appearance_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.request == update.request)
    });
    assert_eq!(after.appearance_receipt.as_ref().unwrap().outcome, Ok(()));
    assert!(update.matches_view(&after), "saved mixed Yandex+Google styles confirmed");
    assert_eq!(after.appearance.gap, MIXED_GAP);
    after
}

fn render(state: &crate::ShellState, view: &CalendarView) -> crate::PreparedView {
    crate::prepare_view_with(
        &state.renderer,
        640.0,
        state.source.as_ref(),
        false,
        &state.saved,
        true,
        &state.calendar_zone,
        &AcceptanceProbe,
        Some(view),
    )
    .expect("the mixed fixture frame renders through the real Paper path")
}

fn assert_mixed_stack<'a>(
    prepared: &'a crate::PreparedView,
    view: &CalendarView,
    rings: usize,
    calendar_layers: usize,
) -> &'a CalendarProjection {
    let projection = prepared.calendar.as_ref().expect("calendar projection");
    assert_eq!(prepared.calendar_view_version, view.version);
    assert_eq!(projection.view_version, view.version);
    assert_eq!(projection.local_layer_count, LOCAL_LAYERS);
    assert_eq!(projection.layers.len(), calendar_layers);
    assert_eq!(prepared.layout.rings.len(), rings);
    assert_eq!(LOCAL_LAYERS + projection.layers.len(), rings);
    for (offset, layer) in projection.layers.iter().enumerate() {
        assert_eq!(layer.layer_index, LOCAL_LAYERS + offset);
        assert!(prepared.layout.band_for_layer(layer.layer_index).is_some());
        assert!(!layer.ring.active_ranges.is_empty());
    }
    assert_eq!(prepared.presentation.width, prepared.presentation.height);
    let thickness_sum: f32 = prepared
        .layout
        .rings
        .iter()
        .map(|ring| ring.drawn_thickness)
        .sum();
    let expected = 640.0
        + 2.0
            * (thickness_sum
                + (prepared.layout.rings.len().saturating_sub(1) as f32)
                    * f32::from(view.appearance.gap));
    assert!(
        (prepared.presentation.width as f32 - expected).abs() <= 0.51,
        "one shared stack: width {} != {expected} for {rings} rings with gap {}",
        prepared.presentation.width,
        view.appearance.gap
    );
    projection
}

#[derive(Debug)]
struct LayerTooltip {
    layer_index: usize,
    calendar: String,
    titles: Vec<String>,
}

/// Hit every displayed calendar band through the real layout+projection and
/// build its tooltip at the event midpoint (12:30 MSK).
fn tooltip_report(prepared: &crate::PreparedView) -> Vec<LayerTooltip> {
    let projection = prepared.calendar.as_ref().expect("calendar projection");
    let now = TooltipNow {
        utc_second: prepared.utc_second,
        local_second: prepared.local_second,
    };
    let mut report = Vec::new();
    for layer in &projection.layers {
        let band = prepared
            .layout
            .band_for_layer(layer.layer_index)
            .expect("calendar band in the same displayed layout");
        let instance = &projection.instances[layer.instances.start];
        let span = instance.spans.first().expect("non-empty dial span");
        let dial = span.start_second + (span.end_second - span.start_second) / 2;
        let angle = dial as f32 * 360.0 / 604_800.0;
        let point = paper::Point::from_polar(
            prepared.layout.center,
            band.centerline_radius,
            angle,
        );
        let target = target_at_physical(
            &prepared.layout,
            prepared.presentation.width,
            projection,
            point.x,
            point.y,
        )
        .expect("the displayed calendar band is hit at the event midpoint");
        assert_eq!(target.layer_index, layer.layer_index);
        let tooltip = build_tooltip(
            projection,
            target.layer_index,
            target.dial_second,
            now,
        )
        .expect("tooltip from the same frame and instance index");
        assert_eq!(tooltip.layer_index, layer.layer_index);
        assert_eq!(
            tooltip.calendar,
            layer.display_name.clone().unwrap_or_else(|| "Календарь".to_owned())
        );
        assert!(!tooltip.matches.is_empty());
        for item in &tooltip.matches {
            assert!(item.when.contains("12:00") && item.when.contains("13:00"), "{}", item.when);
            let countdown = item
                .countdown
                .as_ref()
                .expect("an ongoing fixture event has a countdown");
            assert_eq!(countdown.kind, TooltipCountdownKind::UntilEnd);
            assert_eq!(countdown.minutes, 30);
        }
        report.push(LayerTooltip {
            layer_index: tooltip.layer_index,
            calendar: tooltip.calendar.clone(),
            titles: tooltip.matches.iter().map(|item| item.title.clone()).collect(),
        });
    }
    report
}

fn assert_tooltip_report(prepared: &crate::PreparedView, expected: &[(&str, &[&str])]) {
    let report = tooltip_report(prepared);
    assert_eq!(report.len(), expected.len(), "one tooltip per calendar layer: {report:?}");
    for (calendar, titles) in expected {
        let entry = report
            .iter()
            .find(|entry| entry.calendar == *calendar)
            .unwrap_or_else(|| panic!("no tooltip for {calendar}: {report:?}"));
        let mut got = entry.titles.clone();
        got.sort();
        let mut wanted: Vec<String> = titles.iter().map(|title| (*title).to_owned()).collect();
        wanted.sort();
        assert_eq!(got, wanted, "all matches for {calendar}");
    }
}

fn unpremultiplied_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(bgra.len());
    for pixel in bgra.chunks_exact(4) {
        let alpha = pixel[3] as u32;
        let straight = |channel: u8| -> u8 {
            if alpha == 0 {
                0
            } else {
                ((channel as u32 * 255 + alpha / 2) / alpha).min(255) as u8
            }
        };
        rgba.push(straight(pixel[2]));
        rgba.push(straight(pixel[1]));
        rgba.push(straight(pixel[0]));
        rgba.push(pixel[3]);
    }
    rgba
}

fn write_png(prepared: &crate::PreparedView, name: &str) -> PathBuf {
    assert!(name.starts_with("google-") && name.ends_with(".png"));
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/acceptance")
        .join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let presentation = &prepared.presentation;
    let rgba = unpremultiplied_rgba(&presentation.bgra);
    assert_eq!(
        rgba.len(),
        presentation.width as usize * presentation.height as usize * 4
    );
    let file = File::create(&path).expect("acceptance frame can be created");
    let mut encoder = png::Encoder::new(
        BufWriter::new(file),
        presentation.width,
        presentation.height,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("PNG header");
    writer.write_image_data(&rgba).expect("PNG pixels");
    writer.finish().expect("PNG trailer");
    path
}

fn bytes_contain(haystack: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[test]
fn google_acceptance_mixed_frame_styles_tooltip_visibility_restart_demo_and_schedule_bytes() {
    let fx = setup_mixed("frame");
    let alice = fx.alice;
    let view = apply_mixed_styles(&fx.coordinator, &fx.signal, &fx.view, fx.alice);
    let state = crate::tests::ring_state(fx.local_list.clone(), acceptance_source());
    let prepared = render(&state, &view);
    let projection = assert_mixed_stack(&prepared, &view, 5, 3);

    // The one frame contains two different Google subjects, one Yandex
    // collection and two local schedule rings in absolute shared layers 0..5.
    let google_layers: Vec<_> = projection
        .layers
        .iter()
        .filter(|layer| layer.id.google().is_some())
        .collect();
    assert_eq!(google_layers.len(), 2);
    let mut subs: Vec<&str> = google_layers
        .iter()
        .filter_map(|layer| layer.id.google())
        .map(|key| key.account().sub().as_str())
        .collect();
    subs.sort_unstable();
    assert_eq!(subs, vec![GOOGLE_ONE_SUB, GOOGLE_TWO_SUB]);
    let mut ids: Vec<&str> = google_layers
        .iter()
        .filter_map(|layer| layer.id.google())
        .map(|key| key.calendar_id().as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![GOOGLE_ONE_CAL, GOOGLE_TWO_CAL]);
    assert_eq!(
        projection
            .layers
            .iter()
            .filter(|layer| layer.id.google().is_none())
            .count(),
        1,
        "the Yandex ring is in the same stack"
    );

    // Mixed appearance: one shared gap, three different provider styles.
    let one = projection
        .layers
        .iter()
        .find(|layer| layer.display_name.as_deref() == Some(GOOGLE_ONE_NAME))
        .expect("Google One layer");
    assert_eq!(one.ring.color, GOOGLE_ONE_COLOR);
    assert_eq!(one.ring.thickness, GOOGLE_ONE_THICKNESS);
    let two = projection
        .layers
        .iter()
        .find(|layer| layer.display_name.as_deref() == Some(GOOGLE_TWO_NAME))
        .expect("Google Two layer");
    assert_eq!(two.ring.color, GOOGLE_TWO_COLOR);
    assert_eq!(two.ring.thickness, GOOGLE_TWO_THICKNESS);
    let yandex_layer = projection
        .layers
        .iter()
        .find(|layer| layer.id.google().is_none())
        .expect("Yandex layer");
    assert_eq!(yandex_layer.ring.color, YANDEX_COLOR);
    assert_eq!(yandex_layer.ring.thickness, YANDEX_THICKNESS);
    assert_eq!(view.appearance.gap, MIXED_GAP);

    assert_tooltip_report(
        &prepared,
        &[
            ("Main", &[YANDEX_TITLE]),
            (GOOGLE_ONE_NAME, &[GOOGLE_ONE_TITLES[0], GOOGLE_ONE_TITLES[1]]),
            (GOOGLE_TWO_NAME, &[GOOGLE_TWO_TITLE]),
        ],
    );
    write_png(&prepared, "google-01-mixed-five-rings.png");

    // Visibility is independent: hiding one Google ring leaves every other
    // layer, its tooltip and the local schedules intact; showing it restores
    // the exact same frame bytes.
    fx.coordinator
        .google_set_visible(
            google::gtarget(&view, GOOGLE_ONE_SUB, GOOGLE_ONE_CAL),
            false,
        )
        .unwrap();
    let hidden = google::wait_for(&fx.coordinator, &fx.signal, "Google One hidden", |next| {
        google::gaccount(next, GOOGLE_ONE_SUB)
            .calendars
            .iter()
            .find(|entry| entry.calendar_id.as_str() == GOOGLE_ONE_CAL)
            .is_some_and(|entry| !entry.visible)
            && next.visible_google_calendars().len() == 1
    });
    let hidden_prepared = render(&state, &hidden);
    assert_mixed_stack(&hidden_prepared, &hidden, 4, 2);
    assert_tooltip_report(
        &hidden_prepared,
        &[
            ("Main", &[YANDEX_TITLE]),
            (GOOGLE_TWO_NAME, &[GOOGLE_TWO_TITLE]),
        ],
    );
    write_png(&hidden_prepared, "google-02-google-one-hidden.png");
    fx.coordinator
        .google_set_visible(
            google::gtarget(&hidden, GOOGLE_ONE_SUB, GOOGLE_ONE_CAL),
            true,
        )
        .unwrap();
    let restored = google::wait_for(&fx.coordinator, &fx.signal, "Google One visible again", |next| {
        google::gaccount(next, GOOGLE_ONE_SUB)
            .calendars
            .iter()
            .find(|entry| entry.calendar_id.as_str() == GOOGLE_ONE_CAL)
            .is_some_and(|entry| entry.visible)
            && next.visible_google_calendars().len() == 2
    });
    let restored_prepared = render(&state, &restored);
    assert_mixed_stack(&restored_prepared, &restored, 5, 3);
    assert_eq!(
        restored_prepared.presentation.bgra, prepared.presentation.bgra,
        "show/hide one Google ring changes only that ring; restoring gives the same frame"
    );

    // The one DPAPI vault is opaque to a plaintext reader. The local schedule
    // file is a separate file and stays byte-equal after every calendar flow.
    let vault_bytes = fs::read(&fx.vault_path).expect("the temp DPAPI vault exists");
    for secret in [
        yandex::ALICE,
        yandex::PASSWORD,
        YANDEX_TITLE,
        GOOGLE_ONE_SUB,
        GOOGLE_TWO_SUB,
        GOOGLE_ONE_CAL,
        GOOGLE_TWO_CAL,
        GOOGLE_ONE_NAME,
        GOOGLE_TWO_NAME,
        GOOGLE_ONE_TITLES[0],
        GOOGLE_ONE_TITLES[1],
        GOOGLE_TWO_TITLE,
        ACCESS_ONE,
        REFRESH_ONE,
        ACCESS_TWO,
        REFRESH_TWO,
    ] {
        assert!(
            !bytes_contain(&vault_bytes, secret),
            "the protected vault must not expose fixture secret/content: {secret}"
        );
    }
    assert_eq!(fs::read(&fx.schedule_path).unwrap(), fx.schedule_bytes);
    assert_eq!(fx.storage.load().unwrap().list, fx.local_list);

    // Pause Yandex auto-update (its copy stays visible), then restart the
    // same vault with Google sync disabled. Neither provider may issue a
    // request; the saved mixed frame returns with its styles, verified week
    // and copy age.
    fx.coordinator.set_paused(fx.alice, true).unwrap();
    google::wait_for(&fx.coordinator, &fx.signal, "Yandex paused before restart", |next| {
        next.profile(fx.alice).is_some_and(|profile| profile.paused)
    });
    let google_calls = fx.google.calls().len();
    let yandex_requests = fx.yandex.total_requests();
    fx.coordinator.shutdown();
    fx.coordinator.join_owner();
    fx.clock.set(google::t0() + Duration::from_secs(120));
    let restart_signal = google::Signal::new();
    let notify_signal = restart_signal.clone();
    let notify: ViewNotify = Arc::new(move |version| notify_signal.notify(version));
    let restarted = CalendarCoordinator::start_with(
        CalendarVault::open(&fx.vault_path, fx.yandex.clone()).unwrap(),
        CoordinatorConfig {
            clock: fx.clock.clone(),
            notify: Some(notify),
            google: None,
        },
    );
    restarted.set_zone(Some(google::current_zone())).unwrap();
    let restart_view = google::wait_for(
        &restarted,
        &restart_signal,
        "mixed restart without network",
        |next| {
            next.zone.as_ref().map(|zone| zone.version())
                == Some(google::current_zone().version())
                && next.google_accounts.len() == 2
                && next.visible_google_calendars().len() == 2
                && next.visible_calendar_collections().len() == 1
                && next.google_accounts.iter().all(|account| !account.in_flight)
                && next.profile(alice).is_some_and(|profile| profile.paused)
        },
    );
    assert_eq!(fx.google.calls().len(), google_calls, "no Google request after restart");
    assert_eq!(fx.yandex.total_requests(), yandex_requests, "no Yandex request after restart");
    assert_eq!(
        google::gcal(&restart_view, GOOGLE_ONE_SUB, GOOGLE_ONE_CAL).last_success_age,
        Some(Duration::from_secs(120))
    );
    assert_eq!(restart_view.appearance.gap, MIXED_GAP);
    let restart_prepared = render(&state, &restart_view);
    assert_mixed_stack(&restart_prepared, &restart_view, 5, 3);
    assert_tooltip_report(
        &restart_prepared,
        &[
            ("Main", &[YANDEX_TITLE]),
            (GOOGLE_ONE_NAME, &[GOOGLE_ONE_TITLES[0], GOOGLE_ONE_TITLES[1]]),
            (GOOGLE_TWO_NAME, &[GOOGLE_TWO_TITLE]),
        ],
    );
    assert_eq!(
        restart_prepared.presentation.bgra, prepared.presentation.bgra,
        "offline restart restores the same mixed frame and saved styling"
    );
    write_png(&restart_prepared, "google-03-after-offline-restart.png");
    restarted.shutdown();
    restarted.join_owner();
    drop(restarted);

    // --demo never starts the calendar bridge, never reads the populated vault
    // and renders no calendar or schedule ring (the isolated 640 px base dial).
    let vault_before_demo = fs::read(&fx.vault_path).unwrap();
    let startups_before = crate::calendar_sync::window::startups();
    assert!(crate::start_calendar_bridge(true).is_none());
    assert_eq!(crate::calendar_sync::window::startups(), startups_before);
    let mut demo_state = crate::tests::ring_state(fx.local_list.clone(), acceptance_source());
    demo_state.demo_enabled = true;
    let demo = demo_state.prepare_view().expect("the isolated demo frame renders");
    assert!(demo.calendar.is_none());
    assert!(demo.layout.rings.is_empty());
    assert_eq!((demo.presentation.width, demo.presentation.height), (640, 640));
    write_png(&demo, "google-04-demo-without-access.png");
    assert_eq!(fs::read(&fx.vault_path).unwrap(), vault_before_demo);
    assert_eq!(fs::read(&fx.schedule_path).unwrap(), fx.schedule_bytes);
    assert_eq!(fx.storage.load().unwrap().list, fx.local_list);
}

#[test]
fn google_acceptance_mixed_partial_failure_and_one_google_revocation_keep_other_rings() {
    let fx = setup_mixed("degrade");
    let state = crate::tests::ring_state(fx.local_list.clone(), acceptance_source());
    let alice = fx.alice;

    // A transient failure of Google One's events read: its previous copy stays
    // visible, Google Two and Yandex succeed, and the account's full-success
    // time is not advanced.
    let t300 = google::t0() + Duration::from_secs(300);
    fx.google.push_events(
        GOOGLE_ONE_CAL,
        google::Action::EventsErr(GoogleCalendarError::Transport(GoogleHttpError::Network)),
    );
    google::tick_at(&fx.coordinator, &fx.signal, &fx.clock, t300);
    let view = google::wait_for(
        &fx.coordinator,
        &fx.signal,
        "mixed partial failure settled",
        |next| {
            google::gaccount(next, GOOGLE_ONE_SUB).last_attempt_at == Some(t300)
                && google::gcal(next, GOOGLE_ONE_SUB, GOOGLE_ONE_CAL).status == CollectionStatus::Failed
                && google::gcal(next, GOOGLE_TWO_SUB, GOOGLE_TWO_CAL).last_success_at == Some(t300)
                && next
                    .profile(alice)
                    .and_then(|profile| profile.collection(&yandex::url(yandex::ALICE_MAIN)))
                    .is_some_and(|collection| collection.last_success_at == Some(t300))
        },
    );
    let one = google::gcal(&view, GOOGLE_ONE_SUB, GOOGLE_ONE_CAL);
    assert_eq!(one.instances.len(), 2, "the old complete Google One copy is kept");
    assert_eq!(one.last_success_at, Some(google::t0()));
    assert_eq!(google::gaccount(&view, GOOGLE_ONE_SUB).last_full_success, Some(google::t0()));
    assert_eq!(google::gaccount(&view, GOOGLE_TWO_SUB).last_full_success, Some(t300));
    assert_eq!(
        view.profile(alice)
            .unwrap()
            .collection(&yandex::url(yandex::ALICE_MAIN))
            .unwrap()
            .last_success_at,
        Some(t300)
    );
    assert_eq!(view.visible_google_calendars().len(), 2);

    let partial_frame = render(&state, &view);
    assert_mixed_stack(&partial_frame, &view, 5, 3);
    assert_tooltip_report(
        &partial_frame,
        &[
            ("Main", &[YANDEX_TITLE]),
            (GOOGLE_ONE_NAME, &[GOOGLE_ONE_TITLES[0], GOOGLE_ONE_TITLES[1]]),
            (GOOGLE_TWO_NAME, &[GOOGLE_TWO_TITLE]),
        ],
    );
    write_png(&partial_frame, "google-05-partial-failure-old-copy.png");

    // Two 401s after the one shared refresh confirm revoked access. Only that
    // Google account is hidden; Google Two and Yandex still succeed in the
    // same tick and remain in the frame and its tooltips.
    let t600 = t300 + Duration::from_secs(300);
    fx.google
        .push_events(GOOGLE_ONE_CAL, google::Action::EventsErr(GoogleCalendarError::Unauthorized));
    fx.google
        .push_events(GOOGLE_ONE_CAL, google::Action::EventsErr(GoogleCalendarError::Unauthorized));
    fx.google.push_refresh(google::Action::Refresh(google::tokens(
        GOOGLE_ONE_SUB,
        ACCESS_ONE_RENEWED,
        Some(REFRESH_ONE_RENEWED),
    )));
    google::tick_at(&fx.coordinator, &fx.signal, &fx.clock, t600);
    let revoked = google::wait_for(
        &fx.coordinator,
        &fx.signal,
        "mixed revoked Google One hidden",
        |next| {
            google::gaccount(next, GOOGLE_ONE_SUB).auth_state == GoogleAuthState::LoginRequired
                && google::gcal(next, GOOGLE_TWO_SUB, GOOGLE_TWO_CAL).last_success_at == Some(t600)
                && next
                    .profile(alice)
                    .and_then(|profile| profile.collection(&yandex::url(yandex::ALICE_MAIN)))
                    .is_some_and(|collection| collection.last_success_at == Some(t600))
        },
    );
    assert_eq!(
        google::gcal(&revoked, GOOGLE_ONE_SUB, GOOGLE_ONE_CAL).status,
        CollectionStatus::Unauthorized
    );
    assert!(google::gcal(&revoked, GOOGLE_ONE_SUB, GOOGLE_ONE_CAL).instances.is_empty());
    assert_eq!(revoked.visible_google_calendars().len(), 1);
    assert_eq!(google::gcal(&revoked, GOOGLE_TWO_SUB, GOOGLE_TWO_CAL).status, CollectionStatus::Ready);
    assert_eq!(google::gaccount(&revoked, GOOGLE_TWO_SUB).last_full_success, Some(t600));
    assert_eq!(
        revoked
            .profile(alice)
            .unwrap()
            .collection(&yandex::url(yandex::ALICE_MAIN))
            .unwrap()
            .last_success_at,
        Some(t600)
    );

    let revoked_frame = render(&state, &revoked);
    assert_mixed_stack(&revoked_frame, &revoked, 4, 2);
    assert_tooltip_report(
        &revoked_frame,
        &[
            ("Main", &[YANDEX_TITLE]),
            (GOOGLE_TWO_NAME, &[GOOGLE_TWO_TITLE]),
        ],
    );
    write_png(&revoked_frame, "google-06-google-one-revoked.png");
    assert_eq!(fs::read(&fx.schedule_path).unwrap(), fx.schedule_bytes);
    assert_eq!(fx.storage.load().unwrap().list, fx.local_list);

    fx.coordinator.shutdown();
    fx.coordinator.join_owner();
}
