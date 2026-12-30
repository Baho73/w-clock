use chrono::{DateTime, TimeZone, Utc};

use crate::{
    parse_calendar_data, CalendarError, CalendarWeek, RecurrenceId, FALLBACK_TITLE, Tz,
};

fn date(year: i32, month: u32, day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn zone(name: &str) -> Tz {
    name.parse().unwrap()
}

fn moscow() -> CalendarWeek {
    CalendarWeek::from_monday(date(2026, 12, 28), zone("Europe/Moscow")).unwrap()
}

fn utc(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0).unwrap()
}

fn wrap(events: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//W-Clock tests//EN\r\n{events}END:VCALENDAR\r\n")
}

fn event(uid: &str, start: &str, end: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:{start}\r\nDTEND:{end}\r\nSUMMARY:Event {uid}\r\nEND:VEVENT\r\n"
    )
}

#[test]
fn utc_event_is_typed_and_a_missing_summary_becomes_busy() {
    let data = wrap(
        "BEGIN:VEVENT\r\nUID:u-1\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&data, &moscow(), None).unwrap();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.uid, "u-1");
    assert_eq!(event.title, FALLBACK_TITLE);
    assert_eq!(event.title, "Занято");
    assert_eq!(event.start, utc(2026, 12, 28, 9, 0));
    assert_eq!(event.end, utc(2026, 12, 28, 10, 0));
    assert!(!event.all_day);
    assert!(event.start_date.is_none());
    assert!(event.end_date.is_none());
    assert!(event.recurrence_id.is_none());
    assert!(!event.transparent);
    assert!(!event.tentative);
    assert!(event.location.is_none());
}

#[test]
fn intersects_the_week_half_open_and_keeps_events_that_started_earlier() {
    let mut body = String::new();
    // Started before the week and still running inside it: kept with real edges.
    body.push_str(&event("before", "20261227T200000Z", "20261227T220000Z"));
    // Ends exactly at the week start: excluded.
    body.push_str(&event("ends-at-start", "20261227T190000Z", "20261227T210000Z"));
    // Starts exactly at the week start: included.
    body.push_str(&event("at-start", "20261227T210000Z", "20261227T220000Z"));
    // Ends exactly at the week end: included.
    body.push_str(&event("ends-at-end", "20270103T200000Z", "20270103T210000Z"));
    // Starts exactly at the week end: excluded.
    body.push_str(&event("at-end", "20270103T210000Z", "20270103T220000Z"));
    // Completely after the week: excluded.
    body.push_str(&event("after", "20270104T090000Z", "20270104T100000Z"));
    // Crosses midnight: one interval on two local days.
    body.push_str(&event("midnight", "20261228T233000Z", "20261229T010000Z"));
    body.push_str(&event("inside", "20261230T120000Z", "20261230T130000Z"));

    let events = parse_calendar_data(&wrap(&body), &moscow(), None).unwrap();
    let uids: Vec<&str> = events.iter().map(|event| event.uid.as_str()).collect();
    assert_eq!(
        uids,
        vec!["before", "at-start", "midnight", "inside", "ends-at-end"]
    );
    // The overlapping event keeps its original interval, it is not clamped.
    assert_eq!(events[0].start, utc(2026, 12, 27, 20, 0));
    assert_eq!(events[0].end, utc(2026, 12, 27, 22, 0));
    assert_eq!(events[2].start, utc(2026, 12, 28, 23, 30));
    assert_eq!(events[2].end, utc(2026, 12, 29, 1, 0));
}

#[test]
fn all_day_dates_stay_calendar_dates_and_use_local_midnight_in_the_week_zone() {
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:ad1\r\nDTSTART;VALUE=DATE:20261228\r\nDTEND;VALUE=DATE:20261229\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:ad2\r\nDTSTART;VALUE=DATE:20261230\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:ad3\r\nDTSTART;VALUE=DATE:20261228\r\nDTEND;VALUE=DATE:20261231\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:ad4\r\nDTSTART;VALUE=DATE:20261228\r\nDURATION:P2D\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:zero\r\nDTSTART;VALUE=DATE:20261228\r\nDTEND;VALUE=DATE:20261228\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:out\r\nDTSTART;VALUE=DATE:20270104\r\nDTEND;VALUE=DATE:20270105\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &moscow(), None).unwrap();
    assert_eq!(events.len(), 4);
    let ad1 = events.iter().find(|event| event.uid == "ad1").unwrap();
    assert!(ad1.all_day);
    assert_eq!(ad1.start_date, Some(date(2026, 12, 28)));
    assert_eq!(ad1.end_date, Some(date(2026, 12, 29)));
    assert_eq!(ad1.start, utc(2026, 12, 27, 21, 0));
    assert_eq!(ad1.end, utc(2026, 12, 28, 21, 0));

    let ad2 = events.iter().find(|event| event.uid == "ad2").unwrap();
    assert_eq!(ad2.end_date, Some(date(2026, 12, 31)));
    assert_eq!(ad2.end, utc(2026, 12, 30, 21, 0));

    let ad3 = events.iter().find(|event| event.uid == "ad3").unwrap();
    assert_eq!(ad3.end_date, Some(date(2026, 12, 31)));
    assert_eq!(ad3.end, utc(2026, 12, 30, 21, 0));

    let ad4 = events.iter().find(|event| event.uid == "ad4").unwrap();
    assert_eq!(ad4.start_date, Some(date(2026, 12, 28)));
    // P2D from the 28th covers the 28th and the 29th, ending on the 30th.
    assert_eq!(ad4.end_date, Some(date(2026, 12, 30)));
    assert_eq!(ad4.end, utc(2026, 12, 29, 21, 0));
}

#[test]
fn utc_tzid_and_floating_values_use_the_right_zone() {
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:berlin\r\nDTSTART;TZID=Europe/Berlin:20261228T100000\r\nDTEND;TZID=Europe/Berlin:20261228T110000\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:ny\r\nDTSTART;TZID=America/New_York:20261228T090000\r\nDTEND;TZID=America/New_York:20261228T100000\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:floating\r\nDTSTART:20261228T090000\r\nDTEND:20261228T100000\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:quoted\r\nDTSTART;TZID=\"Europe/Berlin\":20261228T100000\r\nDTEND;TZID=\"Europe/Berlin\":20261228T110000\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:zulu\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &moscow(), None).unwrap();
    let find = |uid: &str| events.iter().find(|event| event.uid == uid).unwrap();
    assert_eq!(find("berlin").start, utc(2026, 12, 28, 9, 0));
    assert_eq!(find("ny").start, utc(2026, 12, 28, 14, 0));
    // Floating date-time is interpreted in the requested week's zone (MSK, UTC+3).
    assert_eq!(find("floating").start, utc(2026, 12, 28, 6, 0));
    assert_eq!(find("quoted").start, utc(2026, 12, 28, 9, 0));
    assert_eq!(find("zulu").start, utc(2026, 12, 28, 9, 0));
}

#[test]
fn an_unknown_tzid_fails_visibly() {
    let data = wrap(
        "BEGIN:VEVENT\r\nUID:bad\r\nDTSTART;TZID=Mars/Olympus:20261228T090000\r\nDTEND;TZID=Mars/Olympus:20261228T100000\r\nEND:VEVENT\r\n",
    );
    assert_eq!(
        parse_calendar_data(&data, &moscow(), None).unwrap_err(),
        CalendarError::InvalidCalendar("unknown TZID")
    );
}

#[test]
fn timezone_definitions_with_their_own_rrules_do_not_count_as_unexpanded_events() {
    let data = wrap(concat!(
        "BEGIN:VTIMEZONE\r\nTZID:Europe/Moscow\r\nBEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0300\r\nTZOFFSETTO:+0300\r\nRRULE:FREQ=YEARLY\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\nUID:zoned\r\nDTSTART;TZID=Europe/Moscow:20261228T120000\r\nDTEND;TZID=Europe/Moscow:20261228T130000\r\nEND:VEVENT\r\n",
    ));
    let events = parse_calendar_data(&data, &moscow(), None).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].start, utc(2026, 12, 28, 9, 0));
}

#[test]
fn unexpanded_recurrence_properties_reject_the_whole_calendar() {
    for rule in [
        "RRULE:FREQ=DAILY;COUNT=3",
        "RDATE:20261229T090000Z",
        "EXDATE:20261229T090000Z",
        "EXRULE:FREQ=WEEKLY",
    ] {
        let data = wrap(&format!(
            concat!(
                "BEGIN:VEVENT\r\nUID:good\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nEND:VEVENT\r\n",
                "BEGIN:VEVENT\r\nUID:rule\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n{}\r\nEND:VEVENT\r\n"
            ),
            rule
        ));
        let error = parse_calendar_data(&data, &moscow(), None).unwrap_err();
        assert_eq!(
            error,
            CalendarError::InvalidCalendar("recurrence properties remain after expand"),
            "{rule}"
        );
    }
}

#[test]
fn expanded_instances_sharing_a_uid_are_all_kept() {
    let mut body = String::new();
    for day in [28u32, 29, 30] {
        body.push_str(&format!(
            "BEGIN:VEVENT\r\nUID:series-1\r\nRECURRENCE-ID:202612{day:02}T090000Z\r\nDTSTART:202612{day:02}T090000Z\r\nDTEND:202612{day:02}T100000Z\r\nSUMMARY:Day {day}\r\nEND:VEVENT\r\n"
        ));
    }
    // Even without RECURRENCE-ID, a server may have expanded same-UID
    // components to distinct starts; UID alone is not a reason to reject them.
    body.push_str("BEGIN:VEVENT\r\nUID:series-2\r\nDTSTART:20261228T140000Z\r\nDTEND:20261228T150000Z\r\nEND:VEVENT\r\n");
    body.push_str("BEGIN:VEVENT\r\nUID:series-2\r\nDTSTART:20261229T140000Z\r\nDTEND:20261229T150000Z\r\nEND:VEVENT\r\n");

    let events = parse_calendar_data(&wrap(&body), &moscow(), None).unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(
        events.iter().filter(|event| event.uid == "series-1").count(),
        3
    );
    assert_eq!(
        events.iter().filter(|event| event.uid == "series-2").count(),
        2
    );
    let first = events
        .iter()
        .find(|event| event.recurrence_id == Some(RecurrenceId::DateTime(utc(2026, 12, 28, 9, 0))))
        .unwrap();
    assert_eq!(first.title, "Day 28");
}

#[test]
fn an_exception_replaces_the_instance_with_the_same_uid_and_recurrence_id() {
    let body = concat!(
        // Instance 28: expanded original plus a moved override.
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261228T090000Z\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:Original 28\r\nSEQUENCE:0\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261228T090000Z\r\nDTSTART:20261228T113000Z\r\nDTEND:20261228T123000Z\r\nSUMMARY:Moved 28\r\nSEQUENCE:1\r\nEND:VEVENT\r\n",
        // Instance 29: cancelled by an override.
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261229T090000Z\r\nDTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\nSUMMARY:Original 29\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261229T090000Z\r\nDTSTART:20261229T090000Z\r\nDTEND:20261229T100000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n",
        // Instance 30: override moved outside the week.
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261230T090000Z\r\nDTSTART:20261230T090000Z\r\nDTEND:20261230T100000Z\r\nSUMMARY:Original 30\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261230T090000Z\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\nSUMMARY:Moved out\r\nSEQUENCE:1\r\nEND:VEVENT\r\n",
        // Instance 31: no override, stays as is.
        "BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20261231T090000Z\r\nDTSTART:20261231T090000Z\r\nDTEND:20261231T100000Z\r\nSUMMARY:Original 31\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &moscow(), None).unwrap();
    let titles: Vec<&str> = events.iter().map(|event| event.title.as_str()).collect();
    assert_eq!(titles, vec!["Moved 28", "Original 31"]);
    assert_eq!(events[0].start, utc(2026, 12, 28, 11, 30));
    assert_eq!(events[0].end, utc(2026, 12, 28, 12, 30));
    assert_eq!(events[0].uid, "series");
    assert_eq!(
        events[0].recurrence_id,
        Some(RecurrenceId::DateTime(utc(2026, 12, 28, 9, 0)))
    );
    assert_eq!(events[1].start, utc(2026, 12, 31, 9, 0));
}

#[test]
fn cancelled_and_owner_declined_instances_are_not_drawn() {
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:cancelled\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:declined-owner\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nATTENDEE;PARTSTAT=DECLINED:mailto:owner@example.test\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:declined-other\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nATTENDEE;PARTSTAT=DECLINED:mailto:someone@example.test\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:accepted-owner\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:OWNER@example.test\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &moscow(), Some("owner@example.test")).unwrap();
    let uids: Vec<&str> = events.iter().map(|event| event.uid.as_str()).collect();
    assert_eq!(uids, vec!["accepted-owner", "declined-other"]);

    // Without an account context the same attendee cannot be attributed.
    let events = parse_calendar_data(&wrap(body), &moscow(), None).unwrap();
    assert_eq!(events.len(), 3);
}

#[test]
fn zero_length_instances_are_not_drawn_and_duration_becomes_the_end() {
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:equal\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T090000Z\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:bare\r\nDTSTART:20261228T090000Z\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:zero-duration\r\nDTSTART:20261228T090000Z\r\nDURATION:PT0S\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:dur\r\nDTSTART:20261228T090000Z\r\nDURATION:PT1H30M\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:two-days\r\nDTSTART;VALUE=DATE:20261228\r\nDURATION:P2D\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &moscow(), None).unwrap();
    let uids: Vec<&str> = events.iter().map(|event| event.uid.as_str()).collect();
    // two-days begins at local midnight (Dec 27 21:00Z), before dur at 09:00Z.
    assert_eq!(uids, vec!["two-days", "dur"]);
    assert_eq!(events[0].end_date, Some(date(2026, 12, 30)));
    assert_eq!(events[1].end, utc(2026, 12, 28, 10, 30));
}

#[test]
fn transparent_and_tentative_events_are_shown_with_their_flags() {
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:soft\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nTRANSP:TRANSPARENT\r\nSTATUS:TENTATIVE\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:hard\r\nDTSTART:20261228T110000Z\r\nDTEND:20261228T120000Z\r\nTRANSP:OPAQUE\r\nSTATUS:CONFIRMED\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &moscow(), None).unwrap();
    assert_eq!(events.len(), 2);
    let soft = events.iter().find(|event| event.uid == "soft").unwrap();
    assert!(soft.transparent);
    assert!(soft.tentative);
    let hard = events.iter().find(|event| event.uid == "hard").unwrap();
    assert!(!hard.transparent);
    assert!(!hard.tentative);
}

#[test]
fn folded_lines_and_escaped_text_are_decoded() {
    let data = wrap(concat!(
        "BEGIN:VEVENT\r\n",
        "UID:fold-1\r\n",
        "DTSTART:20261228T090000Z\r\n",
        "DTEND:20261228T100000Z\r\n",
        "SUMMARY:Team\\, sync\\; Q1\\nPlan and a very long tit\r\n",
        " le continued\r\n",
        "LOCATION:Room\\,\r\n",
        " 42\r\n",
        "END:VEVENT\r\n"
    ));
    let events = parse_calendar_data(&data, &moscow(), None).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].title,
        "Team, sync; Q1\nPlan and a very long title continued"
    );
    assert_eq!(events[0].location.as_deref(), Some("Room,42"));
}

#[test]
fn valarm_properties_are_ignored() {
    let data = wrap(concat!(
        "BEGIN:VEVENT\r\nUID:alarm\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:Real\r\n",
        "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nSUMMARY:Alarm text\r\nDTSTART:20261228T080000Z\r\nEND:VALARM\r\n",
        "END:VEVENT\r\n"
    ));
    let events = parse_calendar_data(&data, &moscow(), None).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].title, "Real");
    assert_eq!(events[0].start, utc(2026, 12, 28, 9, 0));
}

#[test]
fn invalid_events_are_errors_not_silent_skips() {
    let cases: &[(&str, &str)] = &[
        (
            "BEGIN:VEVENT\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nEND:VEVENT\r\n",
            "missing UID",
        ),
        (
            "BEGIN:VEVENT\r\nUID:x\r\nDTEND:20261228T100000Z\r\nEND:VEVENT\r\n",
            "missing DTSTART",
        ),
        (
            "BEGIN:VEVENT\r\nUID:x\r\nDTSTART:not-a-date\r\nDTEND:20261228T100000Z\r\nEND:VEVENT\r\n",
            "invalid DATE-TIME value",
        ),
        (
            "BEGIN:VEVENT\r\nUID:x\r\nDTSTART;VALUE=DATE:20261228\r\nDTEND:20261228T100000Z\r\nEND:VEVENT\r\n",
            "DTEND type does not match DTSTART",
        ),
        (
            "BEGIN:VEVENT\r\nUID:x\r\nDTSTART:20261228T100000Z\r\nDTEND:20261228T090000Z\r\nEND:VEVENT\r\n",
            "event ends before it starts",
        ),
        (
            "BEGIN:VEVENT\r\nUID:x\r\nDTSTART:20261228T090000Z\r\nDURATION:P\r\nEND:VEVENT\r\n",
            "invalid DURATION",
        ),
    ];
    for (body, expected) in cases {
        let error = parse_calendar_data(&wrap(body), &moscow(), None).unwrap_err();
        assert_eq!(error, CalendarError::InvalidCalendar(expected), "{body}");
    }

    let not_calendar = "BEGIN:VEVENT\r\nUID:x\r\nDTSTART:20261228T090000Z\r\nEND:VEVENT\r\n";
    assert_eq!(
        parse_calendar_data(not_calendar, &moscow(), None).unwrap_err(),
        CalendarError::InvalidCalendar("calendar data does not start with VCALENDAR")
    );
    let unterminated = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART:20261228T090000Z\r\nEND:VEVENT\r\n";
    assert_eq!(
        parse_calendar_data(unterminated, &moscow(), None).unwrap_err(),
        CalendarError::InvalidCalendar("unterminated calendar data")
    );
    let garbage = "BEGIN:VCALENDAR\r\nthis line has no colon\r\nEND:VCALENDAR\r\n";
    assert!(matches!(
        parse_calendar_data(garbage, &moscow(), None),
        Err(CalendarError::InvalidCalendar(_))
    ));
}

#[test]
fn fall_back_instances_with_distinct_utc_offsets_are_both_kept() {
    let week = CalendarWeek::from_monday(date(2026, 10, 26), zone("America/New_York")).unwrap();
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:fall\r\nRECURRENCE-ID:20261101T053000Z\r\nDTSTART:20261101T053000Z\r\nDTEND:20261101T063000Z\r\nSUMMARY:First 01:30\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:fall\r\nRECURRENCE-ID:20261101T063000Z\r\nDTSTART:20261101T063000Z\r\nDTEND:20261101T073000Z\r\nSUMMARY:Second 01:30\r\nEND:VEVENT\r\n",
        // A TZID wall time repeated by the fall-back resolves to its first occurrence.
        "BEGIN:VEVENT\r\nUID:wall\r\nDTSTART;TZID=America/New_York:20261101T013000\r\nDTEND;TZID=America/New_York:20261101T023000\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &week, None).unwrap();
    assert_eq!(events.len(), 3);
    let first = events.iter().find(|event| event.title == "First 01:30").unwrap();
    let second = events.iter().find(|event| event.title == "Second 01:30").unwrap();
    let wall = events.iter().find(|event| event.uid == "wall").unwrap();
    assert_eq!(first.start, utc(2026, 11, 1, 5, 30));
    assert_eq!(first.end, utc(2026, 11, 1, 6, 30));
    assert_eq!(second.start, utc(2026, 11, 1, 6, 30));
    assert_eq!(second.end, utc(2026, 11, 1, 7, 30));
    assert_eq!(wall.start, utc(2026, 11, 1, 5, 30));
    // Sorted by start/end: the earlier-offset instance precedes the wall time.
    assert_eq!(events[0].title, "First 01:30");
    assert_eq!(events[1].uid, "wall");
    assert_eq!(events[2].title, "Second 01:30");
}

#[test]
fn debug_never_shows_titles_uids_or_dates() {
    let data = wrap("BEGIN:VEVENT\r\nUID:SECRET-UID-7\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSUMMARY:SECRET-TITLE-7\r\nLOCATION:SECRET-LOCATION-7\r\nEND:VEVENT\r\n");
    let events = parse_calendar_data(&data, &moscow(), None).unwrap();
    let rendered = format!("{events:?}");
    assert!(rendered.contains("CalendarEvent"));
    for sensitive in [
        "SECRET-UID-7",
        "SECRET-TITLE-7",
        "SECRET-LOCATION-7",
        "2026",
        "09:00",
    ] {
        assert!(!rendered.contains(sensitive), "{sensitive} in {rendered}");
    }
    assert!(!format!("{:?}", RecurrenceId::DateTime(utc(2026, 1, 1, 0, 0))).contains("2026"));
}


#[test]
fn nominal_days_and_exact_hours_differ_across_spring_forward() {
    let week = CalendarWeek::from_monday(date(2026, 3, 2), zone("America/New_York")).unwrap();
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:spring-p1d\r\nDTSTART;TZID=America/New_York:20260307T090000\r\nDURATION:P1D\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:spring-pt24h\r\nDTSTART;TZID=America/New_York:20260307T090000\r\nDURATION:PT24H\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:spring-p1dt2h\r\nDTSTART;TZID=America/New_York:20260307T090000\r\nDURATION:P1DT2H\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:spring-floating\r\nDTSTART:20260307T090000\r\nDURATION:P1D\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:spring-utc\r\nDTSTART:20260307T090000Z\r\nDURATION:P1D\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:spring-date\r\nDTSTART;VALUE=DATE:20260308\r\nDURATION:P1D\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &week, None).unwrap();
    let find = |uid: &str| events.iter().find(|event| event.uid == uid).unwrap();

    let p1d = find("spring-p1d");
    assert_eq!(p1d.start, utc(2026, 3, 7, 14, 0));
    assert_eq!(p1d.end, utc(2026, 3, 8, 13, 0));
    assert_eq!(p1d.end - p1d.start, chrono::TimeDelta::hours(23));

    let pt24h = find("spring-pt24h");
    assert_eq!(pt24h.start, utc(2026, 3, 7, 14, 0));
    assert_eq!(pt24h.end, utc(2026, 3, 8, 14, 0));
    assert_eq!(pt24h.end - pt24h.start, chrono::TimeDelta::hours(24));

    // Days are applied first on the local wall clock, then the exact hours.
    let mixed = find("spring-p1dt2h");
    assert_eq!(mixed.end, utc(2026, 3, 8, 15, 0));

    // A floating start uses the week's time zone and has the same nominal day.
    let floating = find("spring-floating");
    assert_eq!(floating.start, utc(2026, 3, 7, 14, 0));
    assert_eq!(floating.end, utc(2026, 3, 8, 13, 0));

    // UTC has no DST, so P1D and PT24H coincide there.
    let zulu = find("spring-utc");
    assert_eq!(zulu.end, utc(2026, 3, 8, 9, 0));
    assert_eq!(zulu.end - zulu.start, chrono::TimeDelta::hours(24));

    // A DATE event is a whole local calendar day across the same transition.
    let all_day = find("spring-date");
    assert!(all_day.all_day);
    assert_eq!(all_day.start_date, Some(date(2026, 3, 8)));
    assert_eq!(all_day.end_date, Some(date(2026, 3, 9)));
    assert_eq!(all_day.end - all_day.start, chrono::TimeDelta::hours(23));
}

#[test]
fn nominal_days_and_exact_hours_differ_across_fall_back() {
    let week = CalendarWeek::from_monday(date(2026, 10, 26), zone("America/New_York")).unwrap();
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:fall-p1d\r\nDTSTART;TZID=America/New_York:20261031T090000\r\nDURATION:P1D\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:fall-pt24h\r\nDTSTART;TZID=America/New_York:20261031T090000\r\nDURATION:PT24H\r\nEND:VEVENT\r\n",
        "BEGIN:VEVENT\r\nUID:fall-date\r\nDTSTART;VALUE=DATE:20261101\r\nDURATION:P1D\r\nEND:VEVENT\r\n",
    );
    let events = parse_calendar_data(&wrap(body), &week, None).unwrap();
    let find = |uid: &str| events.iter().find(|event| event.uid == uid).unwrap();

    let p1d = find("fall-p1d");
    assert_eq!(p1d.start, utc(2026, 10, 31, 13, 0));
    assert_eq!(p1d.end, utc(2026, 11, 1, 14, 0));
    assert_eq!(p1d.end - p1d.start, chrono::TimeDelta::hours(25));

    let pt24h = find("fall-pt24h");
    assert_eq!(pt24h.start, utc(2026, 10, 31, 13, 0));
    assert_eq!(pt24h.end, utc(2026, 11, 1, 13, 0));
    assert_eq!(pt24h.end - pt24h.start, chrono::TimeDelta::hours(24));

    let all_day = find("fall-date");
    assert_eq!(all_day.start_date, Some(date(2026, 11, 1)));
    assert_eq!(all_day.end_date, Some(date(2026, 11, 2)));
    assert_eq!(all_day.end - all_day.start, chrono::TimeDelta::hours(25));
}

#[test]
fn unicode_quoted_parameters_and_large_values_are_handled_without_panics() {
    let huge_title = "Ж".repeat(50_000);
    let big_uid = format!("u-{}", "я".repeat(20_000));
    let body = format!(
        concat!(
            "BEGIN:VEVENT\r\nUID:ю-1🌍\r\n",
            "DTSTART;TZID=\"Europe/Berlin\";X-NOTE=\"a:b;c\":20261228T100000\r\n",
            "DTEND;TZID=\"Europe/Berlin\";X-NOTE=\"a:b;c\":20261228T110000\r\n",
            "SUMMARY:{title}\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:quotes-escape\r\nDTSTART:20261228T120000Z\r\nDTEND:20261228T130000Z\r\n",
            "SUMMARY:\"Особый\" \\, \\n и \\\\ слэш\r\n",
            "ATTENDEE:почта@example.test\r\n",
            "ATTENDEE;PARTSTAT=DECLINED:«владелец»\r\n",
            "END:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:{big_uid}\r\nDTSTART:20261228T140000Z\r\nDTEND:20261228T150000Z\r\n",
            "SUMMARY:   \r\nEND:VEVENT\r\n"
        ),
        title = huge_title,
        big_uid = big_uid
    );
    let events = parse_calendar_data(&wrap(&body), &moscow(), Some("user@example.test")).unwrap();
    assert_eq!(events.len(), 3);

    let unicode = events.iter().find(|event| event.uid == "ю-1🌍").unwrap();
    assert_eq!(unicode.start, utc(2026, 12, 28, 9, 0));
    assert_eq!(unicode.title, huge_title);
    assert_eq!(unicode.title.chars().count(), 50_000);

    let quotes = events.iter().find(|event| event.uid == "quotes-escape").unwrap();
    assert_eq!(quotes.title, "\"Особый\" , \n и \\ слэш");

    // Whitespace-only SUMMARY falls back to "Занято" but a huge UID is kept.
    let big = events
        .iter()
        .find(|event| event.uid.starts_with("u-"))
        .unwrap();
    assert_eq!(big.title, FALLBACK_TITLE);
    assert_eq!(big.uid.chars().count(), 20_002);
}

#[test]
fn oversized_durations_and_broken_utf8_adjacent_values_are_errors_not_panics() {
    for duration in [
        "P999999999999999999999999999999999D",
        "PT999999999999999999999999999999999S",
        "P9223372036854775807D",
        "PT9223372036854775807S",
        "P9223372036854775807W",
        "P2147483648D",
    ] {
        let body = format!(
            "BEGIN:VEVENT\r\nUID:big\r\nDTSTART:20261228T090000Z\r\nDURATION:{duration}\r\nEND:VEVENT\r\n"
        );
        let result = parse_calendar_data(&wrap(&body), &moscow(), None);
        assert!(result.is_err(), "oversized DURATION {duration} must fail visibly");
    }

    // A time-zone identifier with multibyte neighbours must be rejected, not sliced.
    let long_zone = "з".repeat(10_000);
    let body = format!(
        "BEGIN:VEVENT\r\nUID:zone\r\nDTSTART;TZID=\"{long_zone}\":20261228T090000\r\nEND:VEVENT\r\n"
    );
    assert_eq!(
        parse_calendar_data(&wrap(&body), &moscow(), None).unwrap_err(),
        CalendarError::InvalidCalendar("unknown TZID")
    );

    // An oversized SEQUENCE must not overflow: it is treated as unset.
    let body = "BEGIN:VEVENT\r\nUID:seq\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\nSEQUENCE:99999999999999999999999999999999\r\nEND:VEVENT\r\n";
    let events = parse_calendar_data(&wrap(body), &moscow(), None).unwrap();
    assert_eq!(events.len(), 1);

    // A UTF-8 value that is not 7 bytes to a boundary used to be a slicing hazard.
    let body = concat!(
        "BEGIN:VEVENT\r\nUID:attendee-utf8\r\nDTSTART:20261228T090000Z\r\nDTEND:20261228T100000Z\r\n",
        "ATTENDEE;PARTSTAT=DECLINED:почта@example.test\r\n",
        "ATTENDEE;PARTSTAT=DECLINED:\"quote\"@example.test\r\n",
        "END:VEVENT\r\n"
    );
    let events = parse_calendar_data(&wrap(body), &moscow(), Some("user@example.test")).unwrap();
    assert_eq!(events.len(), 1);
}
