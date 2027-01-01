//! M-CALENDAR-SYNC calendar-band tooltip model (T-010).
//!
//! Pure, local-only logic behind the native Windows tooltip of the main
//! clock: for the displayed Paper layout plus the displayed projection of the
//! same frame it maps one physical client point to a calendar band, local dial
//! second and all matching instances, then produces sanitised, ordered text
//! rows with local times, repeated-hour UTC offsets and a local countdown.
//! It never reads the clock, view, vault, network or UI state and it never
//! produces a centre caption: the local schedule countdown is untouched.
//!
//! Debug implementations redact titles, calendar names, times and ranges.

// START_MODULE_CONTRACT
//   PURPOSE: Build the pure calendar-band tooltip model from one displayed Paper layout and one displayed CalendarProjection, including angle rounding, byte/physical-DPI mapping and paged scrolling.
//   SCOPE: Local hit geometry, all-match enumeration in the projection's start/title order, control-character sanitisation, UTC-offset labels for the repeated hour, countdown to start/end, dated local when labels (full year, multi-day ranges) and deterministic scroll/page text. No Win32 window, clock, storage, network, logging or centre-caption change.
//   DEPENDS: M-PAPER, M-CALENDAR-SYNC (projection)
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-WINDOW, M-PAPER
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   TooltipNow - the displayed frame's current UTC second and local dial second for countdowns.
//   TooltipTarget - calendar layer index and local dial second under a physical pixel.
//   TooltipCountdownKind / TooltipCountdown - 'until start' or 'until end' with whole minutes and Russian text.
//   TooltipMatch - sanitised title/time/offset/countdown of one matching instance.
//   CalendarTooltip - one layer's complete ordered match list plus paging/scroll/wheel helpers and text rendering.
//   TooltipWheelRoute / wheel_route - direction-aware routing: scroll over the list, scroll from the original band when a next page exists, otherwise the normal clock zoom.
//   build_tooltip / build_tooltip_for_layer_id - all matches for an absolute layer index or for an identity re-resolved after a frame change.
//   target_at_physical - physical client point + displayed layout/projection + DPI-scaled frame -> calendar layer + dial second (or None in a gap/local/empty band).
//   angle_deg_clockwise_from_top - Paper angle convention (0 = top, clockwise) from a logical centre offset.
//   clean_tooltip_text - remove control and invisible format characters, collapse whitespace, trim.
//   format_utc_offset - UTC+HH:MM / UTC-HH:MM label for a repeated-hour offset.
//   TOOLTIP_PAGE_MATCHES - number of match rows on one tooltip page.
// END_MODULE_MAP

use std::fmt;
use std::ops::Range;

use chrono::{Datelike, NaiveDate};
use w_clock_calendar::FALLBACK_TITLE;

use crate::paper::{LayoutReport, Point};
use super::projection::{
    dial_second_at_angle, CalendarDialSpan, CalendarHit, CalendarLayerId, CalendarProjection,
    DIAL_SECONDS_PER_WEEK,
};

/// Match rows on one tooltip page. When there are more matches the wheel (or
/// any wheel-like delta) scrolls one match per 120 units; all matches remain
/// reachable and the clock is never resized by that wheel.
pub const TOOLTIP_PAGE_MATCHES: usize = 6;
/// The conventional Windows wheel notch. A delta is consumed as `delta / 120`
/// steps, never fed into the clock zoom from inside the tooltip window.
pub const TOOLTIP_WHEEL_STEP: i32 = 120;

/// Result of routing a wheel event while the calendar tooltip may be visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooltipWheelRoute {
    /// Consume the wheel in the tooltip list; do not enter the clock zoom.
    Scroll,
    /// Not over the list nor on the original band with a next page: the
    /// ordinary clock-wheel zoom stays in charge.
    Zoom,
}

fn max_first_page(total: usize) -> usize {
    total.saturating_sub(TOOLTIP_PAGE_MATCHES)
}

fn clamp_first_page(total: usize, scroll: usize) -> usize {
    scroll.min(max_first_page(total))
}

/// Shared first-page arithmetic for scroll helpers and wheel routing. Positive
/// delta scrolls to earlier rows, negative to later rows; one notch is one row
/// and a one-page list never scrolls.
fn next_first_page(total: usize, current: usize, wheel_delta: i32) -> usize {
    let current = clamp_first_page(total, current);
    if wheel_delta == 0 || total <= TOOLTIP_PAGE_MATCHES {
        return current;
    }
    let notch = i64::from(TOOLTIP_WHEEL_STEP);
    let steps = (i64::from(wheel_delta).abs() / notch).max(1) as usize;
    let next = if wheel_delta > 0 {
        current.saturating_sub(steps)
    } else {
        current.saturating_add(steps)
    };
    clamp_first_page(total, next)
}

/// Route one wheel event. `over_tooltip_list` is the visible native tooltip
/// list under the pointer and always consumes the wheel (scrolling if there is
/// a page in that direction, otherwise keeping the list and never zooming).
/// `on_anchor_band` is true when the pointer is still over the calendar band
/// that opened this tooltip; there the wheel is scroll-only while the list has
/// more than one page (at a page edge it is a harmless no-op, not a sudden
/// clock zoom). A one-page list and every point outside the list/band return
/// `Zoom`, so the normal clock wheel works everywhere outside the browsing
/// area and comes back as soon as the pointer leaves the band/list.
pub fn wheel_route(
    delta: i32,
    over_tooltip_list: bool,
    on_anchor_band: bool,
    _current_first: usize,
    match_count: usize,
) -> TooltipWheelRoute {
    if delta == 0 {
        return TooltipWheelRoute::Zoom;
    }
    if over_tooltip_list {
        return TooltipWheelRoute::Scroll;
    }
    if on_anchor_band && match_count > TOOLTIP_PAGE_MATCHES {
        return TooltipWheelRoute::Scroll;
    }
    TooltipWheelRoute::Zoom
}

/// The one frame's time inputs. `utc_second` is the genuine current UTC second
/// (Unix epoch, including the seconds inside the minute), `local_second` is the
/// local wall-clock second inside the displayed Monday-based dial week
/// (0..604800, including the seconds inside the minute). The window supplies a
/// fresh same-zone/same-week reading at hover and while the tooltip is visible;
/// no frame is re-projected for that second-resolution countdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooltipNow {
    pub utc_second: i64,
    pub local_second: u32,
}

/// Result of hit-testing one physical client point against the displayed
/// frame. `layer_index` is the absolute shared-overlay index that Paper
/// reports in `RingLayout::layer_index` (local layers preceding calendars).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooltipTarget {
    pub layer_index: usize,
    pub dial_second: u32,
}

/// Direction of a local dial countdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooltipCountdownKind {
    UntilStart,
    UntilEnd,
}

/// A countdown computed from the displayed frame's real UTC minute (timed
/// events) or local calendar date/second (DATE events). `minutes` is a whole
/// ceiling number of minutes: one to 59 remaining seconds is one minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooltipCountdown {
    pub kind: TooltipCountdownKind,
    pub minutes: u64,
}

impl TooltipCountdown {
    /// Russian countdown line in the same `N ч MM мин` form as the local
    /// centre caption. It is deliberately only a tooltip row detail.
    pub fn text(&self) -> String {
        let verb = match self.kind {
            TooltipCountdownKind::UntilStart => "До начала",
            TooltipCountdownKind::UntilEnd => "До конца",
        };
        format!("{verb}: {} ч {:02} мин", self.minutes / 60, self.minutes % 60)
    }
}

/// One matched instance as the tooltip displays it.
#[derive(Clone, PartialEq, Eq)]
pub struct TooltipMatch {
    /// Index in `CalendarProjection::instances` of exactly this source instance.
    pub instance_index: usize,
    /// Sanitised event title (the calendar fallback is «Занято»).
    pub title: String,
    /// Full local date and time from projection.week_monday + the dial second:
    /// "СБ, 02.01.2027 · 18:00–23:00" (both dates for a multi-day span;
    /// "СБ, 02.01.2027 · весь день" for a DATE event).
    pub when: String,
    /// Distinct local-minus-UTC offsets matched at this dial second, or None
    /// for a DATE event. Several values mean one long instance covers both
    /// occurrences of the repeated hour.
    pub offset: Option<String>,
    /// Countdown to the real UTC start/end (timed) or local date boundary
    /// (DATE); None once the instance has ended. Past matches stay listed.
    pub countdown: Option<TooltipCountdown>,
}

impl fmt::Debug for TooltipMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TooltipMatch")
            .field("instance_index", &self.instance_index)
            .field("title", &"<redacted>")
            .field("when", &"<redacted>")
            .field("offset", &self.offset.as_ref().map(|_| "<set>"))
            .field("countdown", &self.countdown.map(|c| c.kind))
            .finish()
    }
}

/// One calendar layer's complete tooltip at one dial second. Holds every
/// matching instance, sorted by the projection's start-time/title order, so
/// paging never drops a match: `text(scroll)` is the only rendering surface.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarTooltip {
    /// Absolute shared-overlay layer index of this calendar band.
    pub layer_index: usize,
    /// Local dial second under the pointer (0..604800).
    pub dial_second: u32,
    /// Sanitised collection display name; «Календарь» when the server had none.
    pub calendar: String,
    /// All matches, in the exact order returned by `CalendarProjection::hits`:
    /// original UTC start, then sanitised title, then layer/identity.
    pub matches: Vec<TooltipMatch>,
}

impl fmt::Debug for CalendarTooltip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarTooltip")
            .field("matches", &self.matches.len())
            .finish()
    }
}

impl CalendarTooltip {
    /// Highest valid index of the first visible match.
    pub fn max_scroll(&self) -> usize {
        self.matches.len().saturating_sub(TOOLTIP_PAGE_MATCHES)
    }

    /// Clamp any remembered/requested first index to the existing matches.
    pub fn clamp_scroll(&self, scroll: usize) -> usize {
        scroll.min(self.max_scroll())
    }

    /// New first index after one wheel event. Positive delta scrolls towards
    /// the beginning (rows 1..), negative towards later matches. One 120-unit
    /// notch is one match; larger deltas scale. A list fitting on one page
    /// never scrolls.
    pub fn scroll_offset(&self, current: usize, wheel_delta: i32) -> usize {
        next_first_page(self.matches.len(), current, wheel_delta)
    }

    /// Half-open range of match rows on the page for `scroll`.
    pub fn page_range(&self, scroll: usize) -> Range<usize> {
        let start = self.clamp_scroll(scroll);
        let end = (start + TOOLTIP_PAGE_MATCHES).min(self.matches.len());
        start..end
    }

    /// Tooltip text for the page whose first match is `scroll`. Newlines are
    /// `\r\n` as expected by the native Windows tooltip control. Every page
    /// has a numbered counter/footer so the user can tell that more matches
    /// exist; all matches are reachable by scrolling.
    pub fn text(&self, scroll: usize) -> String {
        let range = self.page_range(scroll);
        let mut out = format!("Встречи на это время · {}", self.matches.len());
        for (offset, item) in self.matches[range.clone()].iter().enumerate() {
            out.push_str("\r\n\r\n");
            // The date/time line goes FIRST, before the event title.
            out.push_str(&format!("{}. {}", range.start + offset + 1, item.when));
            out.push_str("\r\n");
            out.push_str(&item.title);
            out.push_str("\r\n");
            out.push_str(&self.calendar);
            if let Some(offset) = &item.offset {
                out.push_str(" · ");
                out.push_str(offset);
            }
            if let Some(countdown) = &item.countdown {
                out.push_str("\r\n");
                out.push_str(&countdown.text());
            }
        }
        if self.matches.len() > TOOLTIP_PAGE_MATCHES {
            out.push_str("\r\n\r\n");
            out.push_str(&format!(
                "{}–{} из {} · колесо мыши — прокрутка",
                range.start + 1,
                range.end,
                self.matches.len()
            ));
        }
        out
    }
}

/// Clockwise-from-top angle in the Paper convention (Monday 00:00 = 0°, the
/// point directly above the centre is 0, right is 90, bottom is 180, left is
/// 270). `dx`/`dy` are logical-pixel offsets from the dial centre. Returns
/// None for the centre itself and for non-finite input. The result is not
/// rounded to a second; the existing `dial_second_at_angle` applies the exact
/// floor mapping including the last-second wrap near 360°.
pub fn angle_deg_clockwise_from_top(dx: f32, dy: f32) -> Option<f32> {
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    if dx == 0.0 && dy == 0.0 {
        return None;
    }
    let degrees = f64::from(dx).atan2(-f64::from(dy)).to_degrees();
    Some(degrees.rem_euclid(360.0) as f32)
}

/// Convert a physical client point (physical pixels of the layered frame)
/// to the logical Paper point using the displayed layout's own centre/scale,
/// not a guessed DPI. A 640-logical frame at 150% is 960 physical pixels;
/// the same physical pixel offset then maps to 96/144 of a logical pixel.
fn logical_point_at_physical(layout: &LayoutReport, physical_side: u32, x: f32, y: f32) -> Option<Point> {
    if physical_side == 0 || !x.is_finite() || !y.is_finite() {
        return None;
    }
    let logical_side = layout.center.x * 2.0;
    if !(logical_side > 0.0) || !logical_side.is_finite() {
        return None;
    }
    let scale = logical_side / physical_side as f32;
    Some(Point::new(x * scale, y * scale))
}

/// Hit-test one physical client point against the displayed Paper layout and
/// the displayed calendar projection of the same frame. Returns None for a
/// gap, a local schedule band, an empty/hidden calendar layer, an angle with
/// no calendar span at this second or a malformed/non-finite point.
///
/// `physical_side` is the actual square frame side in physical pixels
/// (`Presentation::width`). Paper's layout centre is logical-pixel based, so
/// this works at every DPI without re-rendering or asking the current system
/// DPI; a stale frame can never be reinterpreted at a new DPI.
pub fn target_at_physical(
    layout: &LayoutReport,
    physical_side: u32,
    projection: &CalendarProjection,
    x: f32,
    y: f32,
) -> Option<TooltipTarget> {
    let point = logical_point_at_physical(layout, physical_side, x, y)?;
    let band_index = layout.band_index_at_point(point)?;
    let ring = layout.rings.get(band_index)?;
    let layer_index = ring.layer_index;
    projection.layer(layer_index)?;
    let angle = angle_deg_clockwise_from_top(
        point.x - layout.center.x,
        point.y - layout.center.y,
    )?;
    let dial_second = dial_second_at_angle(angle)?;
    Some(TooltipTarget { layer_index, dial_second })
}

/// Remove control (Cc) and invisible format/bidi characters, collapse all
/// whitespace runs to one ASCII space and trim. This is the only function
/// allowed to prepare an event title or calendar display name for the tooltip.
pub fn clean_tooltip_text(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() || is_invisible_format(ch) {
            cleaned.push(' ');
        } else {
            cleaned.push(ch);
        }
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Unicode general-category Cf ranges that are invisible formatting/bidi
/// controls (including zero-width and override characters). Kept explicit:
/// std has no general-category predicate. A visible joiner used by emoji is
/// intentionally treated as a control here so a hostile title cannot reorder
/// tooltip text.
fn is_invisible_format(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x00AD | 0x061C | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F
            | 0xFEFF | 0xFFF9..=0xFFFB | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A | 0xE0000..=0xE007F
    )
}

/// Format one local-minus-UTC offset (seconds) as UTC+HH:MM or UTC-HH:MM.
pub fn format_utc_offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let abs = i64::from(seconds).abs();
    format!("UTC{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60)
}

/// Build the complete tooltip for an absolute shared-overlay layer index and
/// one local dial second from exactly the supplied projection and frame time.
/// None when the layer is not a visible calendar layer or no instance covers
/// that dial second. All matches are kept (never only the first).
pub fn build_tooltip(
    projection: &CalendarProjection,
    layer_index: usize,
    dial_second: u32,
    now: TooltipNow,
) -> Option<CalendarTooltip> {
    let layer = projection.layer(layer_index)?;
    let hits = projection.hits(layer_index, dial_second);
    if hits.is_empty() {
        return None;
    }
    let calendar = clean_tooltip_text(layer.display_name.as_deref().unwrap_or(""));
    let calendar = if calendar.is_empty() {
        "Календарь".to_owned()
    } else {
        calendar
    };
    let mut matches: Vec<TooltipMatch> = hits
        .iter()
        .map(|hit| tooltip_match(projection, hit, now))
        .collect();
    // The projection orders by the raw event title; the visible, sanitised
    // title is the user-visible name. Keep the same start-then-name order but
    // sort by the exact sanitised name shown, with stable identity tie-breaks.
    matches.sort_by(|left, right| {
        let left_instance = &projection.instances[left.instance_index];
        let right_instance = &projection.instances[right.instance_index];
        left_instance
            .event
            .start
            .cmp(&right_instance.event.start)
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left_instance.layer_index.cmp(&right_instance.layer_index))
            .then_with(|| left_instance.id.source_index.cmp(&right_instance.id.source_index))
            .then_with(|| left.instance_index.cmp(&right.instance_index))
    });
    Some(CalendarTooltip { layer_index, dial_second, calendar, matches })
}

/// Re-resolve a tooltip after a frame change by the layer identity, not by
/// the stale absolute index (removing an earlier calendar shifts indexes).
/// None when the same collection is no longer a visible projected layer
/// (401, 403, disconnect, hidden appearance or a new week without it).
pub fn build_tooltip_for_layer_id(
    projection: &CalendarProjection,
    layer_id: &CalendarLayerId,
    dial_second: u32,
    now: TooltipNow,
) -> Option<CalendarTooltip> {
    let layer = projection.layers.iter().find(|layer| &layer.id == layer_id)?;
    build_tooltip(projection, layer.layer_index, dial_second, now)
}

fn tooltip_match(
    projection: &CalendarProjection,
    hit: &CalendarHit<'_>,
    now: TooltipNow,
) -> TooltipMatch {
    let instance = hit.instance;
    let event = &instance.event;
    let title = clean_tooltip_text(&event.title);
    let title = if title.is_empty() {
        FALLBACK_TITLE.to_owned()
    } else {
        title
    };
    let (when, countdown) = if event.all_day {
        (
            all_day_when(event.start_date, event.end_date, &instance.spans, projection.week_monday),
            all_day_countdown(event.start_date, event.end_date, projection.week_monday, now.local_second),
        )
    } else {
        (
            timed_when(&instance.spans, projection.week_monday),
            timed_countdown(event.start, event.end, now.utc_second),
        )
    };
    let offset = if event.all_day || hit.offset_seconds.is_empty() {
        None
    } else {
        Some(
            hit.offset_seconds
                .iter()
                .map(|&seconds| format_utc_offset(seconds))
                .collect::<Vec<_>>()
                .join(", "),
        )
    };
    let instance_index = projection
        .instances
        .iter()
        .position(|candidate| std::ptr::eq(candidate, instance))
        .unwrap_or(usize::MAX);
    TooltipMatch { instance_index, title, when, offset, countdown }
}

fn timed_when(spans: &[CalendarDialSpan], week_monday: NaiveDate) -> String {
    let Some(start) = spans.iter().map(|span| span.start_second).min() else {
        return String::new();
    };
    let end = spans.iter().map(|span| span.end_second).max().unwrap_or(start);
    let (start_day, start_hour, start_minute) = dial_clock(start);
    let (end_day, end_hour, end_minute) = dial_clock(end);
    let start_clock = format!("{start_hour:02}:{start_minute:02}");
    let end_clock = format!("{end_hour:02}:{end_minute:02}");
    let start_date = dial_date(week_monday, start_day);
    let end_date = dial_date(week_monday, end_day);
    if start_day == end_day {
        format!("{} · {start_clock}–{end_clock}", date_label(start_date))
    } else {
        format!(
            "{} · {start_clock} – {} · {end_clock}",
            date_label(start_date),
            date_label(end_date)
        )
    }
}

/// Local dial second -> (weekday index, hour, minute). A boundary at the
/// exclusive week end is shown as Sunday 24:00, never shifted to Monday.
fn dial_clock(second: u32) -> (usize, u32, u32) {
    if second >= DIAL_SECONDS_PER_WEEK {
        return (6, 24, 0);
    }
    let day = (second / 86_400) as usize;
    let in_day = second % 86_400;
    (day, in_day / 3600, (in_day % 3600) / 60)
}

/// The calendar date of a dial weekday index: projection.week_monday is the
/// sole source (never the system date). dial_clock(604800) is Sunday 24:00:
/// its date stays the Sunday of this week, "ВС, <date> · 24:00", and is never
/// shifted to a Monday or allowed to panic.
fn dial_date(week_monday: NaiveDate, day_index: usize) -> NaiveDate {
    week_monday
        .checked_add_days(chrono::Days::new(day_index as u64))
        .unwrap_or(week_monday)
}

const WEEKDAYS: [&str; 7] = ["ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ", "ВС"];

fn all_day_when(
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    spans: &[CalendarDialSpan],
    week_monday: NaiveDate,
) -> String {
    let (Some(start), Some(end)) = (start_date, end_date) else {
        return timed_when(spans, week_monday);
    };
    let start_label = date_label(start);
    let end_label = date_label(end);
    if (end - start).num_days() == 1 {
        format!("{start_label} · весь день")
    } else {
        format!("{start_label} – {end_label} · весь день")
    }
}

/// Weekday, DD.MM.YYYY — the year is always included (for DATE events too).
fn date_label(date: NaiveDate) -> String {
    let weekday = WEEKDAYS[date.weekday().num_days_from_monday() as usize];
    format!(
        "{weekday}, {:02}.{:02}.{:04}",
        date.day(),
        date.month(),
        date.year()
    )
}

fn minutes_until(seconds: i64) -> u64 {
    if seconds <= 0 {
        0
    } else {
        ((seconds as u64).saturating_add(59)) / 60
    }
}

fn timed_countdown(
    start: chrono::DateTime<chrono::Utc>,
    end: chrono::DateTime<chrono::Utc>,
    now_utc_second: i64,
) -> Option<TooltipCountdown> {
    let start_seconds = start.timestamp();
    let end_seconds = end.timestamp();
    if now_utc_second < start_seconds {
        Some(TooltipCountdown {
            kind: TooltipCountdownKind::UntilStart,
            minutes: minutes_until(start_seconds - now_utc_second),
        })
    } else if now_utc_second < end_seconds {
        Some(TooltipCountdown {
            kind: TooltipCountdownKind::UntilEnd,
            minutes: minutes_until(end_seconds - now_utc_second),
        })
    } else {
        None
    }
}

fn all_day_countdown(
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    week_monday: NaiveDate,
    local_second: u32,
) -> Option<TooltipCountdown> {
    let (Some(start), Some(end)) = (start_date, end_date) else {
        return None;
    };
    let start_second = (start - week_monday).num_days() * 86_400;
    let end_second = (end - week_monday).num_days() * 86_400;
    let now = i64::from(local_second);
    if now < start_second {
        Some(TooltipCountdown {
            kind: TooltipCountdownKind::UntilStart,
            minutes: minutes_until(start_second - now),
        })
    } else if now < end_second {
        Some(TooltipCountdown {
            kind: TooltipCountdownKind::UntilEnd,
            minutes: minutes_until(end_second - now),
        })
    } else {
        None
    }
}
