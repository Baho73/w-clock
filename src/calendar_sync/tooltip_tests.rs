//! T-010 tooltip tests: local fixtures only, no network, accounts, files, UI,
//! system clock or centre-caption change.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use url::Url;
use w_clock::paper::{LayoutReport, Point, PointerLayout, RingLayout, WeekdayPlacement};
use w_clock::schedule::Date as ScheduleDate;
use w_clock_calendar::{
    parse_calendar_data, CalendarEvent, CalendarStore, Credentials, HttpRequest, HttpResponse,
    ProfileId, Transport, TransportError,
};

use super::coordinator::{CalendarView, CollectionStatus, CollectionView, ProfileView, SnapshotView};
use super::projection::*;
use super::tooltip::*;
use super::vault::ProfileKey;
use super::zone::{CalendarZone, CalendarZoneCache, WindowsTimeZoneProbe, WindowsZoneKey, ZoneUnavailable};

struct NoTransport;

impl Transport for NoTransport {
    fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        panic!("tooltip tests must not perform network I/O")
    }
}

fn ids(logins: &[&str]) -> Vec<ProfileId> {
    let mut store = CalendarStore::new(Arc::new(NoTransport));
    logins
        .iter()
        .map(|login| {
            let credentials = Credentials::new(*login, "local-fixture-password").unwrap();
            store.login(credentials)
        })
        .collect()
}

struct TzProbe {
    tz: Tz,
    windows: &'static str,
}

impl WindowsTimeZoneProbe for TzProbe {
    fn key(&self) -> Result<WindowsZoneKey, ZoneUnavailable> {
        Ok(WindowsZoneKey::new(self.windows, false))
    }

    fn offset_minutes_at(&self, utc_minute: i64) -> Option<i32> {
        let instant = Utc.timestamp_opt(utc_minute.checked_mul(60)?, 0).single()?;
        let seconds = self
            .tz
            .offset_from_utc_datetime(&instant.naive_utc())
            .fix()
            .local_minus_utc();
        assert_eq!(seconds % 60, 0);
        i32::try_from(seconds / 60).ok()
    }
}

use chrono::Offset;

fn verified_zone(year: u16, month: u8, day: u8, iana: &str, windows: &'static str) -> CalendarZone {
    let tz: Tz = iana.parse().expect("IANA zone exists");
    let monday = ScheduleDate::new(year, month, day).expect("valid Monday");
    CalendarZoneCache::new()
        .update(&TzProbe { tz, windows }, monday)
        .expect("synthetic Windows/IANA agreement")
}

fn utc_week() -> CalendarZone {
    verified_zone(2026, 12, 28, "UTC", "UTC")
}

fn ny_fall() -> CalendarZone {
    verified_zone(2026, 10, 26, "America/New_York", "Eastern Standard Time")
}

fn href(name: &str) -> Url {
    Url::parse(&format!("https://caldav.yandex.ru/calendars/fixture/{name}/")).unwrap()
}

fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, second)
        .single()
        .unwrap()
}

fn second_of(moment: DateTime<Utc>) -> i64 {
    moment.timestamp()
}

fn naive(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn timed(uid: &str, title: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> CalendarEvent {
    CalendarEvent {
        uid: uid.to_owned(),
        recurrence_id: None,
        title: title.to_owned(),
        location: None,
        start,
        end,
        all_day: false,
        start_date: None,
        end_date: None,
        transparent: false,
        tentative: false,
    }
}

fn all_day(uid: &str, title: &str, start_date: NaiveDate, end_date: NaiveDate) -> CalendarEvent {
    // Deliberately unrelated UTC endpoints: the tooltip must use calendar
    // dates for both its time label and its countdown.
    CalendarEvent {
        uid: uid.to_owned(),
        recurrence_id: None,
        title: title.to_owned(),
        location: None,
        start: DateTime::<Utc>::from_timestamp(0, 0).unwrap(),
        end: DateTime::<Utc>::from_timestamp(1, 0).unwrap(),
        all_day: true,
        start_date: Some(start_date),
        end_date: Some(end_date),
        transparent: false,
        tentative: false,
    }
}

fn visible_collection_named(href: Url, display_name: Option<&str>, events: Vec<CalendarEvent>) -> CollectionView {
    CollectionView {
        href,
        display_name: display_name.map(str::to_owned),
        selected: true,
        visible: true,
        forbidden: false,
        status: CollectionStatus::Ready,
        last_attempt_at: None,
        last_success_at: None,
        last_success_age: None,
        error: None,
        next_attempt_at: None,
        snapshot: Some(SnapshotView {
            fetched_at: UNIX_EPOCH,
            events: events.into(),
        }),
    }
}

fn visible_collection(href: Url, events: Vec<CalendarEvent>) -> CollectionView {
    visible_collection_named(href, Some("fixture calendar"), events)
}

fn profile(id: ProfileId, login: &str, collections: Vec<CollectionView>) -> ProfileView {
    ProfileView {
        key: ProfileKey::yandex(login),
        profile: Some(id),
        principal: None,
        paused: false,
        interval_minutes: 5,
        deleting: false,
        authorized: true,
        recovering: false,
        in_flight: false,
        next_refresh_at: None,
        retry_after_until: None,
        last_attempt_at: None,
        last_error: None,
        storage_error: None,
        collections,
    }
}

fn view(zone: CalendarZone, profiles: Vec<ProfileView>) -> CalendarView {
    CalendarView {
        version: 41,
        sampled_at: SystemTime::UNIX_EPOCH,
        zone: Some(zone),
        appearance: super::appearance::CalendarAppearance::default(),
        styles: Vec::new(),
        appearance_receipt: None,
        profiles,
        google_accounts: Vec::new(),
        notice: None,
    }
}

fn plain_style(_profile: &ProfileView, _collection: &CollectionView) -> CalendarRingStyle {
    CalendarRingStyle::new([12, 34, 56], 3)
}

fn single_view(zone: CalendarZone, login: &str, collections: Vec<CollectionView>) -> CalendarView {
    let id = ids(&[login]).remove(0);
    view(zone.clone(), vec![profile(id, login, collections)])
}

fn ring_layout(layer_index: usize, centerline: f32, half: f32) -> RingLayout {
    RingLayout {
        layer_index,
        color: [1, 2, 3],
        thickness: half * 2.0,
        drawn_thickness: half * 2.0,
        centerline_radius: centerline,
        inner_radius: centerline - half,
        outer_radius: centerline + half,
        active_ranges: vec![(0, 10_080)],
    }
}

fn layout_with_rings(rings: Vec<RingLayout>) -> LayoutReport {
    LayoutReport {
        texts: Vec::new(),
        hour_ticks: Vec::new(),
        pointer: PointerLayout {
            angle_deg: 0.0,
            segments: Vec::new(),
            tip: Point::new(0.0, 0.0),
        },
        demo_arcs: Vec::new(),
        rings,
        center: Point::new(320.0, 320.0),
        scale: 1.0,
        gap: 2,
        weekdays: WeekdayPlacement::Inside,
        paper_radius: 310.0,
        pointer_tip_radius: 305.0,
        current_day_underline: None,
        weekend_hatch: Vec::new(),
    }
}

fn now(utc_second: i64, local_second: u32) -> TooltipNow {
    TooltipNow { utc_second, local_second }
}

fn titles(tooltip: &CalendarTooltip) -> Vec<&str> {
    tooltip.matches.iter().map(|item| item.title.as_str()).collect()
}

// ---- cleaning ----------------------------------------------------------

#[test]
fn control_and_invisible_format_characters_are_removed_from_titles_and_calendar() {
    assert_eq!(clean_tooltip_text("  A\nB\tC\u{0007} D\u{202E}E\u{200B}  "), "A B C D E");
    assert_eq!(clean_tooltip_text("\u{0007}\n\t \u{202E}"), "");
    assert_eq!(format_utc_offset(3 * 3600), "UTC+03:00");
    assert_eq!(format_utc_offset(-4 * 3600), "UTC-04:00");
    assert_eq!(format_utc_offset(5 * 3600 + 30 * 60), "UTC+05:30");

    let zone = utc_week();
    let secret = "  Secret\nTitle\u{0007} One\u{202E} X  ";
    let hidden_title = "\u{0007}\n\t\u{200B}";
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection_named(
            href("clean"),
            Some("  Work\nCal\u{202E}\t"),
            vec![
                timed("s", secret, at(2026, 12, 28, 10, 0, 0), at(2026, 12, 28, 11, 0, 0)),
                timed("h", hidden_title, at(2026, 12, 28, 10, 0, 0), at(2026, 12, 28, 11, 0, 0)),
            ],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let tooltip = build_tooltip(
        &projected,
        0,
        10 * 3600 + 15 * 60,
        now(second_of(at(2026, 12, 28, 10, 15, 0)), 10 * 3600 + 15 * 60),
    )
    .unwrap();
    assert_eq!(tooltip.calendar, "Work Cal");
    let titles = titles(&tooltip);
    // Same start: the visible sanitised names, not the raw control prefix,
    // define the name order.
    assert_eq!(titles, ["Secret Title One X", "Занято"]);
    for item in &tooltip.matches {
        assert!(!item.title.chars().any(|ch| ch.is_control() || ch == '\u{202E}' || ch == '\u{200B}'));
    }
    let text = tooltip.text(0);
    let body = text.replace(['\r', '\n'], "");
    assert!(!body.chars().any(|ch| ch.is_control() || ch == '\u{202E}' || ch == '\u{200B}'));
    // Debug output is not a logging path either: it redacts content.
    let debug = format!("{tooltip:?} {projected:?}");
    assert!(!debug.contains("Secret"));
    assert!(!debug.contains("Work Cal"));
    assert!(!debug.contains("10:15"));
}

// ---- angle, physical coordinates and DPI -------------------------------

#[test]
fn paper_angle_and_physical_dpi_mapping_hit_only_calendar_bands() {
    let zone = utc_week();
    let whole_week = timed(
        "whole",
        "Whole week",
        at(2026, 12, 28, 0, 0, 0),
        at(2027, 1, 4, 0, 0, 0),
    );
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(href("whole"), vec![whole_week])],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let layout = layout_with_rings(vec![ring_layout(0, 300.0, 3.0)]);

    // Paper convention: 0 = top, clockwise; 90 = right, 180 = bottom, 270 = left.
    assert_eq!(angle_deg_clockwise_from_top(0.0, -1.0), Some(0.0));
    assert_eq!(angle_deg_clockwise_from_top(1.0, 0.0), Some(90.0));
    assert_eq!(angle_deg_clockwise_from_top(0.0, 1.0), Some(180.0));
    assert_eq!(angle_deg_clockwise_from_top(-1.0, 0.0), Some(270.0));
    assert_eq!(angle_deg_clockwise_from_top(0.0, 0.0), None);
    assert_eq!(angle_deg_clockwise_from_top(f32::NAN, 1.0), None);

    let top = target_at_physical(&layout, 640, &projected, 320.0, 20.0).unwrap();
    let right = target_at_physical(&layout, 640, &projected, 620.0, 320.0).unwrap();
    let bottom = target_at_physical(&layout, 640, &projected, 320.0, 620.0).unwrap();
    let left = target_at_physical(&layout, 640, &projected, 20.0, 320.0).unwrap();
    assert_eq!(top, TooltipTarget { layer_index: 0, dial_second: 0 });
    assert_eq!(right.dial_second, 151_200);
    assert_eq!(bottom.dial_second, 302_400);
    assert_eq!(left.dial_second, 453_600);

    // The same logical band at 150% (960 physical pixels) is 1.5x larger;
    // the physical point is scaled by the displayed frame, not assumed DPI.
    let right_150 = target_at_physical(&layout, 960, &projected, 930.0, 480.0).unwrap();
    let top_150 = target_at_physical(&layout, 960, &projected, 480.0, 30.0).unwrap();
    assert_eq!(right_150.dial_second, 151_200);
    assert_eq!(top_150.dial_second, 0);
    // An unscaled 640 pixel at that frame belongs to a different logical
    // position (not the right edge of a 960-pixel frame): it is in the hole.
    assert!(target_at_physical(&layout, 960, &projected, 620.0, 320.0).is_none());
    // Outside the band, in the centre or beyond the frame: no target.
    assert!(target_at_physical(&layout, 640, &projected, 320.0, 319.0).is_none());
    assert!(target_at_physical(&layout, 640, &projected, 0.0, 0.0).is_none());
    assert!(target_at_physical(&layout, 640, &projected, 640.0, 640.0).is_none());
    assert!(target_at_physical(&layout, 0, &projected, 320.0, 20.0).is_none());

    // A local schedule band (layer 0) and the gap before the calendar layer
    // (layer 1) give no tooltip, even though the calendar layer itself is hot.
    let projected_with_local = project_view(&fixture, 1, plain_style).unwrap();
    let layout = layout_with_rings(vec![
        ring_layout(0, 300.0, 2.0),
        ring_layout(1, 250.0, 3.0),
    ]);
    assert!(target_at_physical(&layout, 640, &projected_with_local, 320.0, 20.0).is_none());
    assert_eq!(
        target_at_physical(&layout, 640, &projected_with_local, 320.0, 70.0),
        Some(TooltipTarget { layer_index: 1, dial_second: 0 })
    );
    // radius 275 lies in the inter-ring gap (outer 263 .. inner 298)
    assert!(target_at_physical(&layout, 640, &projected_with_local, 320.0, 45.0).is_none());

    // An index with no calendar layer (for example a dropped/empty layer) is
    // never looked up just because some ring with that index exists.
    let missing = layout_with_rings(vec![ring_layout(9, 300.0, 3.0)]);
    assert!(target_at_physical(&missing, 640, &projected, 320.0, 20.0).is_none());
}

// ---- all matches, order and scroll -------------------------------------

#[test]
fn all_matches_keep_start_then_title_order_and_scroll_reaches_every_one() {
    let zone = utc_week();
    let mut events = vec![timed(
        "early",
        "Early",
        at(2026, 12, 28, 9, 0, 0),
        at(2026, 12, 28, 11, 0, 0),
    )];
    for title in ["A", "B", "C", "D", "E", "F", "G"] {
        events.push(timed(
            title,
            title,
            at(2026, 12, 28, 10, 0, 0),
            at(2026, 12, 28, 11, 0, 0),
        ));
    }
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(href("many"), events)],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let dial = 10 * 3600 + 15 * 60;
    let tooltip = build_tooltip(
        &projected,
        0,
        dial,
        now(second_of(at(2026, 12, 28, 10, 15, 0)), dial),
    )
    .unwrap();
    let expected = ["Early", "A", "B", "C", "D", "E", "F", "G"];
    assert_eq!(titles(&tooltip), expected);
    assert_eq!(tooltip.matches.len(), 8);
    assert_eq!(tooltip.page_range(0), 0..6);
    assert_eq!(tooltip.max_scroll(), 2);
    assert_eq!(tooltip.page_range(99), 2..8);
    assert_eq!(tooltip.scroll_offset(0, 120), 0);
    assert_eq!(tooltip.scroll_offset(0, -120), 1);
    assert_eq!(tooltip.scroll_offset(2, -120), 2);
    assert_eq!(tooltip.scroll_offset(0, -1200), 2);
    assert_eq!(tooltip.scroll_offset(2, 120), 1);

    // Every match is reachable by scrolling: follow the wheel one notch at a
    // time to the end. Pages overlap (they slide by one match), so only the
    // union of the visited ranges must be all eight matches.
    let mut seen: BTreeSet<usize> = BTreeSet::new();
    let mut scroll = 0usize;
    loop {
        for index in tooltip.page_range(scroll) {
            seen.insert(index);
        }
        let next = tooltip.scroll_offset(scroll, -120);
        if next == scroll {
            break;
        }
        assert!(next > scroll);
        scroll = next;
    }
    assert_eq!(scroll, 2);
    assert_eq!(seen, (0..8).collect::<BTreeSet<_>>());
    assert!(tooltip.text(0).contains("1–6 из 8"));
    assert!(tooltip.text(0).contains("6. ПН, 28.12.2026 · 10:00–11:00\r\nE\r\n"));
    assert!(!tooltip.text(0).contains("\r\nF\r\n"));
    assert!(tooltip.text(2).contains("3–8 из 8"));
    for title in ["Early", "A", "B", "C", "D", "E", "F", "G"] {
        assert!(
            (0..=2).any(|scroll| tooltip.text(scroll).contains(&format!("\r\n{title}\r\n"))),
            "{title} is not on any page"
        );
    }
    // The real title and time appear on the corresponding page, with a count.
    assert!(tooltip.text(0).contains("Встречи на это время · 8"));
    assert!(tooltip.text(0).contains("1. ПН, 28.12.2026 · 09:00–11:00\r\nEarly\r\nfixture calendar · UTC+00:00"));
    assert!(tooltip.text(0).contains("2. ПН, 28.12.2026 · 10:00–11:00\r\nA\r\n"));
}

// ---- countdown boundaries ---------------------------------------------


#[test]
fn wheel_routing_scrolls_from_the_original_band_by_small_steps_and_zooms_outside() {
    // A synthetic list has the same public shape as a built tooltip; routing
    // only needs its match count and current first page.
    let tooltip = CalendarTooltip {
        layer_index: 0,
        dial_second: 0,
        calendar: "Календарь".to_owned(),
        matches: (0..8)
            .map(|index| TooltipMatch {
                instance_index: index,
                title: format!("M{index}"),
                when: "ПН 00:00–01:00".to_owned(),
                offset: None,
                countdown: None,
            })
            .collect(),
    };
    let total = tooltip.matches.len();
    let mut scroll = 0usize;
    let mut pages = Vec::new();
    // Small deltas (one unit, not even a full 120 notch) at the original
    // calendar band: every step with a next page scrolls one row and is never
    // routed to the clock zoom; together they reach the last page (match 8).
    for _ in 0..6 {
        assert_eq!(
            wheel_route(-1, false, true, scroll, total),
            TooltipWheelRoute::Scroll
        );
        pages.push(tooltip.page_range(scroll));
        scroll = tooltip.scroll_offset(scroll, -1);
    }
    pages.push(tooltip.page_range(scroll));
    assert_eq!(scroll, 2);
    let seen: BTreeSet<usize> = pages.iter().flat_map(|range| range.clone()).collect();
    assert_eq!(seen, (0..8).collect::<BTreeSet<_>>(), "all 8 matches reachable from the band");
    // At the last page an extra downward step is consumed as a no-op: while
    // the pointer is still on the original band a multi-page list never lets
    // the wheel suddenly resize the clock.
    assert_eq!(wheel_route(-120, false, true, scroll, total), TooltipWheelRoute::Scroll);
    assert_eq!(tooltip.scroll_offset(scroll, -120), scroll);
    // There is a previous page in the other direction while mid-list.
    assert_eq!(wheel_route(120, false, true, scroll, total), TooltipWheelRoute::Scroll);
    assert_eq!(tooltip.scroll_offset(scroll, 120), 1);
    // At the first page an upward wheel is likewise a consumed no-op.
    assert_eq!(wheel_route(120, false, true, 0, total), TooltipWheelRoute::Scroll);
    assert_eq!(tooltip.scroll_offset(0, 120), 0);
    // Directly over the visible list always scrolls (or is consumed) and never
    // zooms, even at an end, on a one-page list, and regardless of the band.
    for (current, count) in [(0, total), (2, total), (0, 2)] {
        assert_eq!(wheel_route(-120, true, false, current, count), TooltipWheelRoute::Scroll);
        assert_eq!(wheel_route(120, true, false, current, count), TooltipWheelRoute::Scroll);
    }
    // Outside the list and off the original band the ordinary zoom returns.
    assert_eq!(wheel_route(-120, false, false, 0, total), TooltipWheelRoute::Zoom);
    assert_eq!(wheel_route(120, false, false, 1, total), TooltipWheelRoute::Zoom);
    // An anchor band whose list fits one page (no further pages) leaves the
    // wheel to the ordinary clock zoom. A zero delta is never a scroll.
    assert_eq!(wheel_route(-120, false, true, 0, 2), TooltipWheelRoute::Zoom);
    assert_eq!(wheel_route(0, true, true, 0, total), TooltipWheelRoute::Zoom);
}


#[test]
fn timed_countdown_uses_the_frame_real_utc_second_and_past_has_none() {
    let zone = utc_week();
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("countdown"),
            vec![timed(
                "one",
                "One",
                at(2026, 12, 28, 10, 0, 0),
                at(2026, 12, 28, 11, 0, 0),
            )],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let dial = 10 * 3600 + 30 * 60;
    let countdown_at = |hour: u32, minute: u32| -> Option<TooltipCountdown> {
        let local_second = hour * 3600 + minute * 60;
        let tooltip = build_tooltip(
            &projected,
            0,
            dial,
            now(second_of(at(2026, 12, 28, hour, minute, 0)), local_second),
        )
        .unwrap();
        tooltip.matches[0].countdown
    };
    assert_eq!(
        countdown_at(9, 0),
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 60 })
    );
    assert_eq!(
        countdown_at(9, 59),
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 1 })
    );
    // At the exact start the event is current: the countdown flips to its end.
    assert_eq!(
        countdown_at(10, 0),
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 60 })
    );
    assert_eq!(
        countdown_at(10, 30),
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 30 })
    );
    // At the exclusive end the match still covers the hovered dial second, but
    // its countdown is gone (a passed event is listed without one).
    assert_eq!(countdown_at(11, 0), None);
    assert_eq!(countdown_at(12, 0), None);
    assert_eq!(
        TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 60 }.text(),
        "До начала: 1 ч 00 мин"
    );
    assert_eq!(
        TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 30 }.text(),
        "До конца: 0 ч 30 мин"
    );
    // This module has no caption API: the local centre countdown stays owned
    // by the existing window/Paper path and is not changed here.
}


#[test]
fn timed_countdown_uses_seconds_inside_the_minute_at_30_second_boundaries() {
    let zone = utc_week();
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("seconds"),
            vec![
                timed(
                    "ends30",
                    "Ends at :30",
                    at(2026, 12, 28, 10, 0, 0),
                    at(2026, 12, 28, 10, 0, 30),
                ),
                timed(
                    "starts30",
                    "Starts at :30",
                    at(2026, 12, 28, 10, 0, 30),
                    at(2026, 12, 28, 10, 1, 0),
                ),
                timed(
                    "starts50",
                    "Starts at :50",
                    at(2026, 12, 28, 10, 0, 50),
                    at(2026, 12, 28, 10, 1, 30),
                ),
            ],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let build = |dial: u32, hour: u32, minute: u32, second: u32| {
        build_tooltip(
            &projected,
            0,
            dial,
            now(second_of(at(2026, 12, 28, hour, minute, second)), dial),
        )
        .unwrap()
    };
    let ends_at_15 = 10 * 3600 + 15;
    let starts_at_45 = 10 * 3600 + 45;
    let both_at_55 = 10 * 3600 + 55;

    // 10:00:45: the event that ended at :30 is passed — even though its dial
    // second at :15 still matches — so there is no countdown, not 'до конца'.
    let ended = build(ends_at_15, 10, 0, 45);
    assert_eq!(titles(&ended), ["Ends at :30"]);
    assert_eq!(ended.matches[0].countdown, None);

    // Its neighbour that started at :30 is current at :45 (not 'до начала').
    let started = build(starts_at_45, 10, 0, 45);
    assert_eq!(titles(&started), ["Starts at :30"]);
    assert_eq!(
        started.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 1 })
    );

    // Just before the boundary (:29) both still refer to their start/end.
    let before_end = build(ends_at_15, 10, 0, 29);
    assert_eq!(
        before_end.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 1 })
    );
    let before_start = build(starts_at_45, 10, 0, 29);
    assert_eq!(
        before_start.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 1 })
    );

    // At exactly 10:00:30 the half-open end disappears and the half-open start
    // becomes current in the same second (no minute-floor lag).
    let at_end = build(ends_at_15, 10, 0, 30);
    assert_eq!(at_end.matches[0].countdown, None);
    let at_start = build(starts_at_45, 10, 0, 30);
    assert_eq!(
        at_start.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 1 })
    );

    // At dial 10:00:55 the :30 event is running and the :50 event is upcoming:
    // in the same tooltip one row counts to its end and the other to its start.
    let both = build(both_at_55, 10, 0, 45);
    assert_eq!(titles(&both), ["Starts at :30", "Starts at :50"]);
    assert_eq!(
        both.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 1 })
    );
    assert_eq!(
        both.matches[1].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 1 })
    );

    // At 10:00:55 the :50 event is current, so its countdown flips to end.
    let c_current = build(both_at_55, 10, 0, 55);
    assert_eq!(
        c_current.matches[1].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 1 })
    );
}

// ---- repeated hour -----------------------------------------------------

#[test]
fn fall_back_lists_both_copies_with_distinct_offsets_and_own_countdowns() {
    let zone = ny_fall();
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("fall"),
            vec![
                timed(
                    "fall",
                    "First 01:30",
                    at(2026, 11, 1, 5, 30, 0),
                    at(2026, 11, 1, 6, 0, 0),
                ),
                timed(
                    "fall",
                    "Second 01:30",
                    at(2026, 11, 1, 6, 30, 0),
                    at(2026, 11, 1, 7, 0, 0),
                ),
                timed(
                    "span",
                    "Span",
                    at(2026, 11, 1, 5, 30, 0),
                    at(2026, 11, 1, 7, 0, 0),
                ),
            ],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let dial = 6 * 86_400 + 6300; // Sunday 01:45 local, both copies exist
    assert_eq!(projected.hits(0, dial).len(), 3);
    let build = |hour: u32, minute: u32| {
        build_tooltip(
            &projected,
            0,
            dial,
            now(second_of(at(2026, 11, 1, hour, minute, 0)), dial),
        )
        .unwrap()
    };
    // 06:10Z: the first 01:30 copy ended, the second has not begun yet, Span
    // is active. Same local dial second, three different real-time states.
    let tooltip = build(6, 10);
    assert_eq!(titles(&tooltip), ["First 01:30", "Span", "Second 01:30"]);
    assert_eq!(tooltip.matches[0].offset.as_deref(), Some("UTC-04:00"));
    assert_eq!(tooltip.matches[1].offset.as_deref(), Some("UTC-05:00, UTC-04:00"));
    assert_eq!(tooltip.matches[2].offset.as_deref(), Some("UTC-05:00"));
    assert_eq!(tooltip.matches[0].countdown, None);
    assert_eq!(
        tooltip.matches[1].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 50 })
    );
    assert_eq!(
        tooltip.matches[2].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 20 })
    );
    assert!(tooltip.text(0).contains("UTC-05:00, UTC-04:00"));
    assert!(tooltip.text(0).contains("UTC-04:00"));
    assert_eq!(tooltip.matches[0].when, "ВС, 01.11.2026 · 01:30–02:00");
    // DST fall-back: every repeated-hour match uses the Sunday dial date;
    // the full-span match keeps its 01:00–02:00 dial range.
    let whens: Vec<&str> = tooltip.matches.iter().map(|item| item.when.as_str()).collect();
    assert_eq!(whens, vec![
        "ВС, 01.11.2026 · 01:30–02:00",
        "ВС, 01.11.2026 · 01:00–02:00",
        "ВС, 01.11.2026 · 01:30–02:00",
    ]);
    // 05:50Z: both 01:30 copies are still ahead or active and the offsets stay
    // distinct; a repeated-hour copy gets its own countdown, never a shared one.
    let early = build(5, 50);
    assert_eq!(
        early.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 10 })
    );
    assert_eq!(
        early.matches[1].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 70 })
    );
    assert_eq!(
        early.matches[2].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 40 })
    );
    // At the first copy's exclusive end it is already passed while the second
    // is exactly one hour away; at 06:00Z the order/titles do not collapse.
    let boundary = build(6, 0);
    assert_eq!(boundary.matches[0].countdown, None);
    assert_eq!(
        boundary.matches[2].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 30 })
    );
}

// ---- DATE and floating ------------------------------------------------

#[test]
fn date_tooltip_uses_calendar_dates_and_date_boundaries_without_utc_shift() {
    let zone = ny_fall();
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(
            href("date"),
            vec![all_day("date", "Date Sunday", naive(2026, 11, 1), naive(2026, 11, 2))],
        )],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    assert_eq!(projected.week_monday, naive(2026, 10, 26));
    let dial = 6 * 86_400 + 12 * 3600;
    let build = |local_second: u32| {
        build_tooltip(&projected, 0, dial, now(0, local_second)).unwrap()
    };
    let before = build(6 * 86_400 - 60);
    let item = &before.matches[0];
    assert_eq!(item.title, "Date Sunday");
    assert_eq!(item.when, "ВС, 01.11.2026 · весь день");
    assert_eq!(item.offset, None, "DATE has no repeated-hour offset");
    assert_eq!(
        item.countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilStart, minutes: 1 })
    );
    // Local midnight opens the day (the exact boundary is current); the date
    // path must not use the deliberately unrelated 1970 UTC endpoints.
    let start = build(6 * 86_400);
    assert_eq!(
        start.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 1440 })
    );
    let noon = build(dial);
    assert_eq!(
        noon.matches[0].countdown,
        Some(TooltipCountdown { kind: TooltipCountdownKind::UntilEnd, minutes: 720 })
    );
    // The exclusive end date's midnight has no countdown; the date match stays
    // listed at the hovered Sunday dial second (it is from the same projection).
    assert_eq!(build(7 * 86_400).matches[0].countdown, None);
}

#[test]
fn parsed_date_and_floating_events_use_dates_and_the_week_zone_for_tooltips() {
    let zone = ny_fall();
    let data = concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n",
        "BEGIN:VEVENT\r\nUID:date\r\nDTSTART;VALUE=DATE:20261028\r\nDTEND;VALUE=DATE:20261029\r\nSUMMARY:Date local\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:floating\r\nDTSTART:20261028T093000\r\nDTEND:20261028T100000\r\nSUMMARY:Floating local\r\nEND:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let events = parse_calendar_data(data, zone.calendar_week(), None).unwrap();
    assert_eq!(events.len(), 2);
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(href("parsed"), events)],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let dial = 2 * 86_400 + 9 * 3600 + 30 * 60; // Wednesday 09:30 local
    let tooltip = build_tooltip(
        &projected,
        0,
        dial,
        now(second_of(at(2026, 10, 28, 13, 0, 0)), dial),
    )
    .unwrap();
    let titles = titles(&tooltip);
    assert_eq!(titles, ["Date local", "Floating local"]);
    let date = &tooltip.matches[0];
    let floating = &tooltip.matches[1];
    assert_eq!(date.when, "СР, 28.10.2026 · весь день");
    assert_eq!(floating.when, "СР, 28.10.2026 · 09:30–10:00");
    assert_eq!(floating.offset.as_deref(), Some("UTC-04:00"));
    assert_eq!(date.offset, None);
    // Both instances are current or upcoming at 13:00Z and therefore count down.
    assert!(date.countdown.is_some());
    assert!(floating.countdown.is_some());
}

// ---- loss of rights, removal, week change -----------------------------

#[test]
fn rights_loss_forbidden_disconnect_and_week_change_leave_no_tooltip_for_the_layer() {
    let zone = utc_week();
    let people = ids(&["alice@example.test", "bob@example.test"]);
    let alice_href = href("alice");
    let bob_href = href("bob");
    let event = timed(
        "one",
        "One",
        at(2026, 12, 28, 10, 0, 0),
        at(2026, 12, 28, 11, 0, 0),
    );
    let original = view(
        zone.clone(),
        vec![
            profile(
                people[0],
                "alice@example.test",
                vec![visible_collection(alice_href, vec![event.clone()])],
            ),
            profile(
                people[1],
                "bob@example.test",
                vec![visible_collection(bob_href, vec![event])],
            ),
        ],
    );
    let dial = 10 * 3600 + 30 * 60;
    let now_value = now(second_of(at(2026, 12, 28, 10, 30, 0)), dial);
    let projected = project_view(&original, 0, plain_style).unwrap();
    assert_eq!(projected.layers.len(), 2);
    let bob_layer_id = projected.layers[1].id.clone();
    assert!(build_tooltip(&projected, 1, dial, now_value).is_some());

    // 401: the whole account is no longer authorized. The surviving bob layer
    // shifts from index 1 to 0; identity lookup still finds it, index 1 is gone.
    let mut after_401 = original.clone();
    after_401.profiles[0].authorized = false;
    let after_401 = project_view(&after_401, 0, plain_style).unwrap();
    assert_eq!(after_401.layers.len(), 1);
    assert_eq!(after_401.layers[0].id, bob_layer_id);
    assert_eq!(after_401.layers[0].layer_index, 0);
    assert!(build_tooltip(&after_401, 1, dial, now_value).is_none());
    assert!(build_tooltip_for_layer_id(&after_401, &bob_layer_id, dial, now_value).is_some());
    let alice_layer_id = projected.layers[0].id.clone();
    assert!(build_tooltip_for_layer_id(&after_401, &alice_layer_id, dial, now_value).is_none());

    // 403: the collection is forbidden even while its old snapshot is present.
    let mut after_403 = original.clone();
    after_403.profiles[1].collections[0].forbidden = true;
    after_403.profiles[1].collections[0].status = CollectionStatus::Forbidden;
    let after_403 = project_view(&after_403, 0, plain_style).unwrap();
    assert!(after_403.layers.iter().all(|layer| layer.id != bob_layer_id));
    assert!(build_tooltip_for_layer_id(&after_403, &bob_layer_id, dial, now_value).is_none());
    assert!(build_tooltip(&after_403, 1, dial, now_value).is_none());

    // Disconnect removes the profile: no layer for either identity remains.
    let disconnected = view(zone.clone(), Vec::new());
    let disconnected = project_view(&disconnected, 0, plain_style).unwrap();
    assert!(disconnected.layers.is_empty());
    assert!(build_tooltip_for_layer_id(&disconnected, &bob_layer_id, dial, now_value).is_none());

    // The same identity after a week change: the old week's events no longer
    // project, so a tooltip anchored to that layer cannot survive the new week.
    let next_week = verified_zone(2027, 1, 4, "UTC", "UTC");
    let next_view = view(next_week, original.profiles.clone());
    let next = project_view(&next_view, 0, plain_style).unwrap();
    assert!(next.layers.is_empty());
    assert!(build_tooltip_for_layer_id(&next, &bob_layer_id, dial, now_value).is_none());
}

// ---- C-TOOLTIP-DATE-HEADER: dated first line of every block -------------

#[test]
fn tooltip_block_starts_with_full_dated_time_before_title_calendar_and_countdown() {
    let zone = utc_week();
    let event = timed(
        "tyre",
        "Тир",
        at(2027, 1, 2, 18, 0, 0),
        at(2027, 1, 2, 23, 0, 0),
    );
    let fixture = single_view(
        zone,
        "alice@example.test",
        vec![visible_collection(href("dated"), vec![event])],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    assert_eq!(projected.week_monday, naive(2026, 12, 28));
    // Saturday 2 January 2027, 18:00 UTC (this zone is UTC).
    let dial = 5 * 86_400 + 18 * 3600;
    let tooltip = build_tooltip(
        &projected,
        0,
        dial + 60,
        now(second_of(at(2027, 1, 2, 18, 30, 0)), dial + 60),
    )
    .unwrap();
    assert_eq!(tooltip.matches[0].when, "СБ, 02.01.2027 · 18:00–23:00");
    assert_eq!(tooltip.matches[0].title, "Тир");

    let text = tooltip.text(0);
    assert!(text.starts_with(
        "Встречи на это время · 1\r\n\r\n1. СБ, 02.01.2027 · 18:00–23:00\r\nТир\r\nfixture calendar · UTC+00:00\r\n"
    ), "{text}");
    assert!(text.contains("До конца:"), "countdown is still the last line: {text}");
    // Date/time precedes the title, which precedes the calendar line.
    let date_pos = text.find("02.01.2027").unwrap();
    let title_pos = text.find("Тир").unwrap();
    let calendar_pos = text.find("fixture calendar").unwrap();
    assert!(date_pos < title_pos && title_pos < calendar_pos, "{text}");
    assert!(date_pos < text.find("18:00–23:00").unwrap());

    // The date comes only from projection.week_monday + the dial second, not
    // from the countdown "now": a completely different now gives the same when.
    let far_now = build_tooltip(&projected, 0, dial + 60, now(0, dial + 60)).unwrap();
    assert_eq!(far_now.matches[0].when, tooltip.matches[0].when);
    let other_now = build_tooltip(
        &projected,
        0,
        dial + 60,
        now(second_of(at(2030, 6, 1, 0, 0, 0)), dial + 60),
    )
    .unwrap();
    assert_eq!(other_now.matches[0].when, "СБ, 02.01.2027 · 18:00–23:00");
}

#[test]
fn timed_when_shows_both_dates_across_midnight_multiday_and_the_week_end() {
    let zone = utc_week();
    let events = vec![
        timed(
            "night",
            "Ночная",
            at(2026, 12, 31, 23, 0, 0),
            at(2027, 1, 1, 1, 0, 0),
        ),
        timed(
            "long",
            "Долгая",
            at(2026, 12, 29, 8, 0, 0),
            at(2026, 12, 31, 10, 0, 0),
        ),
        timed(
            "weekend",
            "Выходные",
            at(2027, 1, 2, 23, 0, 0),
            at(2027, 1, 4, 0, 0, 0),
        ),
    ];
    let fixture = single_view(
        zone.clone(),
        "alice@example.test",
        vec![visible_collection(href("multi"), events)],
    );
    let projected = project_view(&fixture, 0, plain_style).unwrap();
    let tooltip_at = |dial: u32| build_tooltip(&projected, 0, dial, now(0, dial)).unwrap();

    // Year changes across midnight: both dates include the year.
    let night_dial = 3 * 86_400 + 23 * 3600;
    let night = tooltip_at(night_dial + 60);
    assert_eq!(night.matches[0].when, "ЧТ, 31.12.2026 · 23:00 – ПТ, 01.01.2027 · 01:00");

    // Several days, both dates and both times are explicit.
    let long_dial = 86_400 + 8 * 3600;
    let long = tooltip_at(long_dial + 60);
    assert_eq!(long.matches[0].when, "ВТ, 29.12.2026 · 08:00 – ЧТ, 31.12.2026 · 10:00");

    // A span ending at the exclusive week end: dial_clock(604800) is Sunday
    // 24:00; the date stays the week's Sunday (no Monday shift, no panic).
    let weekend_dial = 5 * 86_400 + 23 * 3600;
    let weekend = tooltip_at(weekend_dial + 60);
    assert_eq!(weekend.matches[0].when, "СБ, 02.01.2027 · 23:00 – ВС, 03.01.2027 · 24:00");
    let late_sunday_dial = 6 * 86_400 + 23 * 3600;
    assert_eq!(weekend.matches[0].when, "СБ, 02.01.2027 · 23:00 – ВС, 03.01.2027 · 24:00");

    // The same boundary but a same-day span: 23:00–24:00 on Sunday.
    let single_fixture = single_view(
        zone,
        "bob@example.test",
        vec![visible_collection(
            href("sunday"),
            vec![timed(
                "sunday-late",
                "Воскресенье",
                at(2027, 1, 3, 23, 0, 0),
                at(2027, 1, 4, 0, 0, 0),
            )],
        )],
    );
    let single_projected = project_view(&single_fixture, 0, plain_style).unwrap();
    let single = build_tooltip(&single_projected, 0, late_sunday_dial + 60, now(0, late_sunday_dial + 60)).unwrap();
    assert_eq!(single.matches[0].when, "ВС, 03.01.2027 · 23:00–24:00");
}

#[test]
fn all_day_when_includes_the_year_for_single_and_multiday_ranges() {
    let zone = utc_week();
    let single_fixture = single_view(
        zone.clone(),
        "alice@example.test",
        vec![visible_collection(
            href("all-day-single"),
            vec![all_day("vacation", "Отпуск", naive(2027, 1, 2), naive(2027, 1, 3))],
        )],
    );
    let single_projected = project_view(&single_fixture, 0, plain_style).unwrap();
    let dial = 5 * 86_400 + 12 * 3600;
    let single = build_tooltip(&single_projected, 0, dial, now(0, dial)).unwrap();
    assert_eq!(single.matches[0].when, "СБ, 02.01.2027 · весь день");
    let text = single.text(0);
    assert!(text.contains("1. СБ, 02.01.2027 · весь день\r\nОтпуск\r\nfixture calendar"));
    assert!(!text.contains("fixture calendar ·"), "DATE has no UTC-offset suffix: {text}");

    let multi_fixture = single_view(
        zone,
        "bob@example.test",
        vec![visible_collection(
            href("all-day-multi"),
            vec![all_day("new-year", "Новогодние", naive(2026, 12, 31), naive(2027, 1, 3))],
        )],
    );
    let multi_projected = project_view(&multi_fixture, 0, plain_style).unwrap();
    let multi_dial = 3 * 86_400 + 60;
    let multi = build_tooltip(&multi_projected, 0, multi_dial, now(0, multi_dial)).unwrap();
    assert_eq!(
        multi.matches[0].when,
        "ЧТ, 31.12.2026 – ВС, 03.01.2027 · весь день"
    );
}
