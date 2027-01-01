//! M-CALENDAR-SYNC projection: verified calendar week to neutral Paper layers and an instance index.
//!
//! T-006. This module is pure: it reads one already verified `CalendarView`
//! and its `CalendarZone`, never the clock, files, network, UI or settings
//! storage. The caller supplies the visible week and per-layer ring style
//! parameters (colour and thickness). The result is one immutable value:
//! neutral `paper::RingLayer` slots for the shared stack and a separate
//! second-resolution instance index for the tooltip/focus code.
//!
//! Dial coordinates are local wall-clock seconds since Monday 00:00 in the
//! verified week (0..604800). They match `WeekSnapshot::minute_of_week * 60`
//! and the fixed 7 x 24 dial, not elapsed UTC time. On a fall-back week both
//! 02:xx hours map to the same dial interval and hit results carry their
//! distinct UTC offsets; on a spring-forward week the missing hour stays a
//! gap. Timed events are split at offset changes before projection, kept as
//! one instance, and only their drawing ranges are merged. DATE events map
//! their calendar dates directly; their UTC endpoints are intentionally not
//! used. Floating times have already been resolved by M-CALENDAR in the
//! verified week zone and arrive here as ordinary UTC `CalendarEvent`s.
//!
//! This module never produces a centre caption: the local ring countdown is
//! owned by the existing window/Paper path.

// START_MODULE_CONTRACT
//   PURPOSE: Project one verified CalendarView and CalendarZone pair into neutral shared-stack Paper layers and a separate, unmerged, second-precision instance index for T-007/T-010.
//   SCOPE: Pure calendar view filtering, constant-offset splitting, local-dial seconds, DATE date mapping, Paper RingLayer ranges, per-instance hit index and angle conversion. No storage, clock, network, UI, schedule rules or centre countdown changes.
//   DEPENDS: M-CALENDAR-SYNC, M-CALENDAR, M-PAPER
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-PAPER
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarRingStyle - caller-supplied colour and 1..=16 thickness for one calendar layer (not stored here).
//   CalendarLayerId - provider-typed layer identity: Yandex with ProfileId and href, or Google(GoogleCalendarKey sub+calendarId); never a fake URL or ProfileId; Debug redacts href/calendarId.
//   CalendarEventKey / CalendarInstanceId - provider-typed source event identity: Yandex uid+recurrence_id or Google event_id, plus source_index; Debug redacts content.
//   CalendarDialSpan - one constant-offset part of an instance in local dial seconds; None offset means a DATE event.
//   CalendarInstance - one source event instance, its original CalendarEvent and its split dial spans (never duplicated by splitting).
//   CalendarLayerProjection - absolute shared-overlay layer index, sanitised-by-consumer display name, style parameters, neutral Paper RingLayer, instance range.
//   CalendarIndexSpan / CalendarLayerIndex / CalendarIndex - separate span index per layer; hits group spans by instance, never by merged drawing arcs.
//   CalendarHit - one matching instance plus the distinct offsets that matched at that dial second.
//   CalendarProjection - versioned result: view/zone versions, verified week Monday for DATE tooltip countdowns, generated layers, instances, index and hit queries.
//   CalendarProjectionError - safe refusal for a missing/mismatched zone, bad thickness or layer-index overflow.
//   project / project_view - project with an explicitly matching verified zone, or with the zone already bound in the view.
//   project_calendar - spelling of project_view for T-007 callers.
//   dial_second_at_angle / angle_deg_at_dial_second - clockwise-from-top angle <-> local dial second helpers for T-010.
// END_MODULE_MAP

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use chrono::{DateTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use url::Url;
use w_clock_calendar::{CalendarEvent, ProfileId, RecurrenceId};

use super::coordinator::{
    CalendarView, CollectionStatus, CollectionView, GoogleDatedInstance, GoogleInstanceTime,
    ProfileView,
};
use super::identity::{
    CalendarCollectionKey, CalendarProvider, GoogleCalendarKey, GoogleEventId,
};
use super::zone::{CalendarZone, CalendarZoneVersion};
use crate::paper::RingLayer;

/// Seconds on the fixed 7 x 24 local week dial.
pub const DIAL_SECONDS_PER_WEEK: u32 = 604_800;
/// Minutes on the fixed 7 x 24 local week dial (Paper's active_range space).
pub const DIAL_MINUTES_PER_WEEK: u16 = 10_080;

// ---- caller parameters ------------------------------------------------

/// Ring style parameters for one calendar layer. They are input only: this
/// module has no settings store and no default product colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CalendarRingStyle {
    /// sRGB colour, as for any other Paper `RingLayer`.
    pub color: [u8; 3],
    /// Logical pixel thickness at base diameter 640; validated to 1..=16.
    pub thickness: u8,
}

impl CalendarRingStyle {
    /// Plain constructor; `project` validates the thickness.
    pub const fn new(color: [u8; 3], thickness: u8) -> Self {
        Self { color, thickness }
    }
}

// ---- identity and content-free Debug ----------------------------------

/// Identity of one calendar collection layer, provider-typed. Yandex keeps
/// its live ProfileId and collection href; Google uses its stable account
/// key (verified sub) and the opaque calendarId. No fake URL or ProfileId is
/// made for Google. `Debug` never prints the href or the calendarId.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum CalendarLayerId {
    Yandex { profile: ProfileId, calendar: Url },
    Google(GoogleCalendarKey),
}

impl CalendarLayerId {
    pub fn provider(&self) -> CalendarProvider {
        match self {
            Self::Yandex { .. } => CalendarProvider::Yandex,
            Self::Google(_) => CalendarProvider::Google,
        }
    }

    /// The Yandex live profile id, or None for a Google layer.
    pub fn yandex_profile(&self) -> Option<ProfileId> {
        match self {
            Self::Yandex { profile, .. } => Some(*profile),
            Self::Google(_) => None,
        }
    }

    /// The Yandex collection href, or None for a Google layer.
    pub fn yandex_calendar(&self) -> Option<&Url> {
        match self {
            Self::Yandex { calendar, .. } => Some(calendar),
            Self::Google(_) => None,
        }
    }

    /// The Google account+calendarId key, or None for a Yandex layer.
    pub fn google(&self) -> Option<&GoogleCalendarKey> {
        match self {
            Self::Google(key) => Some(key),
            Self::Yandex { .. } => None,
        }
    }
}

impl fmt::Debug for CalendarLayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Yandex { profile, .. } => f
                .debug_struct("CalendarLayerId::Yandex")
                .field("profile", profile)
                .field("calendar", &"<redacted>")
                .finish(),
            Self::Google(key) => f
                .debug_tuple("CalendarLayerId::Google")
                .field(key)
                .finish(),
        }
    }
}

/// Provider-typed identity of the source event of one expanded instance.
/// Yandex keeps iCalendar UID + RECURRENCE-ID; Google uses the event `id`
/// (never iCalUID). `Debug` redacts every identifying value.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum CalendarEventKey {
    Yandex {
        uid: String,
        recurrence_id: Option<RecurrenceId>,
    },
    Google { event_id: GoogleEventId },
}

impl fmt::Debug for CalendarEventKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Yandex { recurrence_id, .. } => f
                .debug_struct("CalendarEventKey::Yandex")
                .field("uid", &"<redacted>")
                .field("recurrence_id", &recurrence_id.map(|_| "<redacted>"))
                .finish(),
            Self::Google { event_id } => f
                .debug_struct("CalendarEventKey::Google")
                .field("event_id", event_id)
                .finish(),
        }
    }
}

/// Identity of one expanded calendar instance: its provider-typed layer,
/// its provider-typed event key and its index in the source snapshot. The
/// source index keeps values distinct even if a caller-made fixture repeats
/// an event id. `Debug` redacts the event key and its dates.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CalendarInstanceId {
    pub layer: CalendarLayerId,
    pub event: CalendarEventKey,
    pub source_index: usize,
}

impl CalendarInstanceId {
    /// The Yandex iCalendar UID, or None for a Google instance.
    pub fn yandex_uid(&self) -> Option<&str> {
        match &self.event {
            CalendarEventKey::Yandex { uid, .. } => Some(uid),
            CalendarEventKey::Google { .. } => None,
        }
    }

    /// The Yandex RECURRENCE-ID, or None when absent or for Google.
    pub fn yandex_recurrence_id(&self) -> Option<RecurrenceId> {
        match &self.event {
            CalendarEventKey::Yandex { recurrence_id, .. } => *recurrence_id,
            CalendarEventKey::Google { .. } => None,
        }
    }

    /// The Google event id, or None for a Yandex instance.
    pub fn google_event_id(&self) -> Option<&GoogleEventId> {
        match &self.event {
            CalendarEventKey::Google { event_id } => Some(event_id),
            CalendarEventKey::Yandex { .. } => None,
        }
    }
}

impl fmt::Debug for CalendarInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarInstanceId")
            .field("layer", &self.layer)
            .field("event", &self.event)
            .field("source_index", &self.source_index)
            .finish()
    }
}

// ---- projected values --------------------------------------------------

/// One constant-offset part of a timed instance, or one DATE event range, in
/// local dial seconds from Monday 00:00: `[start_second, end_second)`.
/// `offset_seconds` is local-minus-UTC for a timed part and `None` for a DATE
/// event. Spans are never merged across instances; splitting a timed event
/// at an offset change keeps all of its parts in the same `CalendarInstance`.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarDialSpan {
    pub start_second: u32,
    pub end_second: u32,
    pub offset_seconds: Option<i32>,
}

impl fmt::Debug for CalendarDialSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarDialSpan")
            .field("range", &"<redacted>")
            .field("offset_seconds", &self.offset_seconds)
            .finish()
    }
}

/// One source calendar instance with all of its dial pieces. This is the
/// index's unit of identity: a timed instance split at an offset change is
/// still exactly one `CalendarInstance`, while `spans` has one part per
/// constant-offset piece. The original event is kept for title and countdown
/// logic in T-010; its `Debug` is already redacted by M-CALENDAR.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarInstance {
    pub id: CalendarInstanceId,
    /// Absolute index in the shared `RingOverlay::rings`.
    pub layer_index: usize,
    pub event: CalendarEvent,
    pub spans: Vec<CalendarDialSpan>,
}

impl fmt::Debug for CalendarInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarInstance")
            .field("id", &self.id)
            .field("layer_index", &self.layer_index)
            .field("event", &self.event)
            .field("spans", &self.spans.len())
            .finish()
    }
}

/// One visible non-empty calendar layer for the shared Paper stack.
/// `ring` is the neutral renderer input; `layer_index` is already the
/// absolute index in the shared overlay (local ring layers + calendar
/// layers). `instances` is the half-open range of matching entries in
/// `CalendarProjection::instances`.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarLayerProjection {
    pub id: CalendarLayerId,
    /// Display name of the collection from the same view, or None when the
    /// server did not supply one. Used by the window-side tooltip (T-010);
    /// Debug never prints it. The value is not part of the layer identity.
    pub display_name: Option<String>,
    pub layer_index: usize,
    pub ring: RingLayer,
    pub instances: std::ops::Range<usize>,
}

impl fmt::Debug for CalendarLayerProjection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarLayerProjection")
            .field("id", &self.id)
            .field("display_name", &self.display_name.as_ref().map(|_| "<redacted>"))
            .field("layer_index", &self.layer_index)
            .field("color", &self.ring.color)
            .field("thickness", &self.ring.thickness)
            .field("active_ranges", &self.ring.active_ranges.len())
            .field("instances", &self.instances.len())
            .finish()
    }
}

/// One unmerged index span: `instance_index` points into
/// `CalendarProjection::instances`, and the range is in local dial seconds.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarIndexSpan {
    pub instance_index: usize,
    pub start_second: u32,
    pub end_second: u32,
    pub offset_seconds: Option<i32>,
}

impl fmt::Debug for CalendarIndexSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarIndexSpan")
            .field("instance_index", &self.instance_index)
            .field("range", &"<redacted>")
            .field("offset_seconds", &self.offset_seconds)
            .finish()
    }
}

/// The unmerged span index of one calendar layer.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarLayerIndex {
    pub layer_index: usize,
    pub spans: Vec<CalendarIndexSpan>,
}

impl fmt::Debug for CalendarLayerIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarLayerIndex")
            .field("layer_index", &self.layer_index)
            .field("spans", &self.spans.len())
            .finish()
    }
}

/// Separate instance index for every calendar layer. It is not derived from
/// the merged drawing ranges: overlapping instances and pieces of one split
/// instance keep their own entries here.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CalendarIndex {
    pub layers: Vec<CalendarLayerIndex>,
}

/// One matching instance for a dial second/angle. Distinct `offset_seconds`
/// are the distinct UTC offsets of the matched timed parts (ascending), so
/// the two fall-back hours can be told apart. Empty for a DATE event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarHit<'a> {
    pub instance: &'a CalendarInstance,
    pub offset_seconds: Vec<i32>,
}

/// One complete, one-version projection for the shared Paper stack and the
/// separate instance index. `view_version` and `zone_version` are copied from
/// the exact inputs; callers must replace the frame and index together when
/// the view version changes. No caption/countdown field exists here on
/// purpose: the central countdown stays local and owned by the window.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarProjection {
    pub view_version: u64,
    pub zone_version: CalendarZoneVersion,
    /// Monday of the verified local week this projection belongs to. Tooltip
    /// countdown for DATE events uses the calendar dates against this date,
    /// never their UTC endpoints. Debug does not print the date (meeting data).
    pub week_monday: chrono::NaiveDate,
    /// Number of local layers supplied to `project` (its calendar layers are
    /// offset by this count). After a caller interleaves the stack by a saved
    /// unified order and remaps all layer indexes this count still describes
    /// the source local layers; it is no longer necessarily a contiguous
    /// prefix of `layers`.
    pub local_layer_count: usize,
    pub layers: Vec<CalendarLayerProjection>,
    pub instances: Vec<CalendarInstance>,
    pub index: CalendarIndex,
}

impl fmt::Debug for CalendarProjection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarProjection")
            .field("view_version", &self.view_version)
            .field("zone_version", &self.zone_version.get())
            .field("local_layer_count", &self.local_layer_count)
            .field("layers", &self.layers.len())
            .field("instances", &self.instances.len())
            .field("index_layers", &self.index.layers.len())
            .finish()
    }
}

/// Why a calendar projection was refused. Variants carry only
/// indexes/numbers, never URLs, titles, dates or credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarProjectionError {
    /// `CalendarView::zone` is `None`: the calendar projection is hidden.
    MissingZone,
    /// The explicitly supplied zone is not exactly the zone bound in the view.
    ZoneMismatch,
    /// A supplied ring style is outside Paper's 1..=16 thickness range.
    InvalidThickness { layer_index: usize, thickness: u8 },
    /// `local_layer_count + layer ordinal` does not fit in `usize`.
    LayerIndexOverflow,
}

impl fmt::Display for CalendarProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingZone => f.write_str("verified calendar zone is missing; calendar projection is hidden"),
            Self::ZoneMismatch => f.write_str("calendar zone does not match the zone bound in the view"),
            Self::InvalidThickness { layer_index, thickness } => write!(
                f,
                "calendar layer {layer_index}: thickness {thickness} is outside 1..=16"
            ),
            Self::LayerIndexOverflow => f.write_str("calendar layer index would overflow"),
        }
    }
}

impl std::error::Error for CalendarProjectionError {}

// ---- projection entry points ------------------------------------------

/// Project a view with the verified zone already bound in `view.zone`.
/// Equivalent to calling `project` with `view.zone.as_ref()`.
pub fn project_view<F>(
    view: &CalendarView,
    local_layer_count: usize,
    style_for: F,
) -> Result<CalendarProjection, CalendarProjectionError>
where
    F: FnMut(&ProfileView, &CollectionView) -> CalendarRingStyle,
{
    match view.zone.as_ref() {
        Some(zone) => project(view, zone, local_layer_count, style_for),
        None => Err(CalendarProjectionError::MissingZone),
    }
}

/// Alias with a name that reads well from T-007. See [`project_view`].
pub fn project_calendar<F>(
    view: &CalendarView,
    local_layer_count: usize,
    style_for: F,
) -> Result<CalendarProjection, CalendarProjectionError>
where
    F: FnMut(&ProfileView, &CollectionView) -> CalendarRingStyle,
{
    project_view(view, local_layer_count, style_for)
}

/// Project one `CalendarView` together with its verified `CalendarZone`.
/// The zone must be the exact zone bound in `view.zone` (same version: a
/// Windows-id rename with an equal offset is already a different version).
/// `local_layer_count` is the number of source layers before the calendar
/// layers in the shared `RingOverlay::rings` (usually the local overlay's
/// `rings.len()`, including any empty local source layers).
///
/// Only collections returned by `view.visible_calendar_collections()` are
/// considered: selected, visible, authorized and not forbidden, with a
/// snapshot. Collections whose snapshot yields no dial range are skipped, so
/// empty snapshots never take a layer index or stack space. The style
/// closure is called only for layers that will actually exist and is the
/// only styling input; no preference is stored here.
pub fn project<F>(
    view: &CalendarView,
    zone: &CalendarZone,
    local_layer_count: usize,
    mut style_for: F,
) -> Result<CalendarProjection, CalendarProjectionError>
where
    F: FnMut(&ProfileView, &CollectionView) -> CalendarRingStyle,
{
    match view.zone.as_ref() {
        Some(bound) if bound == zone => {}
        Some(_) => return Err(CalendarProjectionError::ZoneMismatch),
        None => return Err(CalendarProjectionError::MissingZone),
    }

    let week = zone.calendar_week();
    let week_monday = week.monday();
    let timezone = week.timezone();
    let week_start = week.start_utc().timestamp();
    let week_end = week.end_utc().timestamp();
    let monday_midnight = week
        .monday()
        .and_hms_opt(0, 0, 0)
        .expect("a valid Monday always has a midnight NaiveDateTime");
    let transitions = offset_transitions(timezone, week_start, week_end);

    let mut layers: Vec<CalendarLayerProjection> = Vec::new();
    let mut instances: Vec<CalendarInstance> = Vec::new();

    for (profile, collection) in view.visible_calendar_collections() {
        let Some(profile_id) = profile.profile else {
            // Defensive: build_view never authorizes a profile without an id.
            continue;
        };
        // The view helper already applies these gates; keeping the explicit
        // checks here makes the projection's admission rule local and total.
        if profile.deleting
            || !profile.authorized
            || !collection.selected
            || !collection.visible
            || collection.forbidden
            || matches!(
                collection.status,
                CollectionStatus::Forbidden | CollectionStatus::Unauthorized
            )
        {
            continue;
        }
        let Some(snapshot) = collection.snapshot.as_ref() else {
            continue;
        };
        if snapshot.events.is_empty() {
            continue;
        }

        let layer_id = CalendarLayerId::Yandex {
            profile: profile_id,
            calendar: collection.href.clone(),
        };
        let mut pending: Vec<(CalendarInstanceId, CalendarEvent, Vec<CalendarDialSpan>)> = Vec::new();
        for (source_index, event) in snapshot.events.iter().enumerate() {
            let spans = match event_spans(event, zone, monday_midnight, week_start, week_end, &transitions) {
                Some(spans) => spans,
                None => continue,
            };
            if spans.is_empty() {
                continue;
            }
            let id = CalendarInstanceId {
                layer: layer_id.clone(),
                event: CalendarEventKey::Yandex {
                    uid: event.uid.clone(),
                    recurrence_id: event.recurrence_id,
                },
                source_index,
            };
            pending.push((id, event.clone(), spans));
        }
        if pending.is_empty() {
            continue;
        }

        let layer_index = local_layer_count
            .checked_add(layers.len())
            .ok_or(CalendarProjectionError::LayerIndexOverflow)?;
        let style = style_for(profile, collection);
        if !(1..=16).contains(&style.thickness) {
            return Err(CalendarProjectionError::InvalidThickness {
                layer_index,
                thickness: style.thickness,
            });
        }

        let instance_start = instances.len();
        let mut drawing: Vec<(u16, u16)> = Vec::new();
        for (id, event, mut spans) in pending {
            spans.sort_by_key(|span| (span.start_second, span.end_second, span.offset_seconds));
            drawing.extend(spans.iter().map(minute_range_of_span));
            instances.push(CalendarInstance { id, layer_index, event, spans });
        }
        let mut active_ranges = merge_minute_ranges(drawing);
        if active_ranges.is_empty() {
            // This can only happen if every span was degenerate; keep the
            // layer non-empty invariant anyway and do not leave holes in the
            // shared layer indexes.
            instances.truncate(instance_start);
            continue;
        }
        active_ranges.shrink_to_fit();
        layers.push(CalendarLayerProjection {
            id: layer_id,
            display_name: collection.display_name.clone(),
            layer_index,
            ring: RingLayer {
                color: style.color,
                thickness: style.thickness,
                active_ranges,
            },
            instances: instance_start..instances.len(),
        });
    }

    // The Google rings are appended to the same shared stack (after the
    // Yandex ones), never into a separate overlay. The view's ONE Google
    // admission rule (visible_google_calendars) decides which calendars
    // exist; this loop does not filter a second time.
    for (account, calendar) in view.visible_google_calendars() {
        let google_key = GoogleCalendarKey::new(
            account.account.clone(),
            calendar.calendar_id.clone(),
        );
        let layer_id = CalendarLayerId::Google(google_key.clone());
        // A unique Google event id is its whole identity: its source_index is
        // 0 regardless of any other id present. Adding or removing a
        // neighbouring event therefore never changes another instance's
        // CalendarInstanceId. Only a duplicated id (a caller-made fixture)
        // gets the ordinal among its own duplicates, in input order.
        // Google "Show as free" (transparent=true) is not busy time: such an
        // instance produces no span, instance, index/hits entry or tooltip and
        // is ignored BEFORE ids are counted, so it cannot affect the ordinal
        // identity of an opaque event with the same id. The cached snapshot and
        // the calendar's visibility/selection are never modified here.
        let mut id_counts: BTreeMap<&GoogleEventId, usize> = BTreeMap::new();
        for instance in calendar.instances.iter().filter(|instance| !instance.transparent) {
            *id_counts.entry(&instance.event_id).or_insert(0) += 1;
        }
        let mut duplicate_ordinal: BTreeMap<&GoogleEventId, usize> = BTreeMap::new();
        let mut pending: Vec<(CalendarInstanceId, CalendarEvent, Vec<CalendarDialSpan>)> =
            Vec::new();
        for instance in calendar.instances.iter().filter(|instance| !instance.transparent) {
            let source_index = if id_counts[&instance.event_id] > 1 {
                let ordinal = duplicate_ordinal.entry(&instance.event_id).or_insert(0);
                let value = *ordinal;
                *ordinal += 1;
                value
            } else {
                0
            };
            let event = google_instance_event(instance, zone);
            let spans = match event_spans(
                &event,
                zone,
                monday_midnight,
                week_start,
                week_end,
                &transitions,
            ) {
                Some(spans) => spans,
                None => continue,
            };
            if spans.is_empty() {
                continue;
            }
            let id = CalendarInstanceId {
                layer: layer_id.clone(),
                event: CalendarEventKey::Google {
                    event_id: instance.event_id.clone(),
                },
                source_index,
            };
            pending.push((id, event, spans));
        }
        if pending.is_empty() {
            continue;
        }

        let layer_index = local_layer_count
            .checked_add(layers.len())
            .ok_or(CalendarProjectionError::LayerIndexOverflow)?;
        let style = view.style_for_key(&CalendarCollectionKey::Google(google_key));
        if !(1..=16).contains(&style.thickness) {
            return Err(CalendarProjectionError::InvalidThickness {
                layer_index,
                thickness: style.thickness,
            });
        }
        let style: CalendarRingStyle = style.into();

        let instance_start = instances.len();
        let mut drawing: Vec<(u16, u16)> = Vec::new();
        for (id, event, mut spans) in pending {
            spans.sort_by_key(|span| (span.start_second, span.end_second, span.offset_seconds));
            drawing.extend(spans.iter().map(minute_range_of_span));
            instances.push(CalendarInstance { id, layer_index, event, spans });
        }
        let mut active_ranges = merge_minute_ranges(drawing);
        if active_ranges.is_empty() {
            instances.truncate(instance_start);
            continue;
        }
        active_ranges.shrink_to_fit();
        layers.push(CalendarLayerProjection {
            id: layer_id,
            display_name: calendar.display_name.clone(),
            layer_index,
            ring: RingLayer {
                color: style.color,
                thickness: style.thickness,
                active_ranges,
            },
            instances: instance_start..instances.len(),
        });
    }

    let mut index_layers = Vec::with_capacity(layers.len());
    for layer in &layers {
        let mut spans = Vec::new();
        for instance_index in layer.instances.clone() {
            for span in &instances[instance_index].spans {
                spans.push(CalendarIndexSpan {
                    instance_index,
                    start_second: span.start_second,
                    end_second: span.end_second,
                    offset_seconds: span.offset_seconds,
                });
            }
        }
        spans.sort_by_key(|span| {
            (
                span.start_second,
                span.end_second,
                span.instance_index,
                span.offset_seconds,
            )
        });
        index_layers.push(CalendarLayerIndex { layer_index: layer.layer_index, spans });
    }

    Ok(CalendarProjection {
        view_version: view.version,
        zone_version: zone.version(),
        week_monday,
        local_layer_count,
        layers,
        instances,
        index: CalendarIndex { layers: index_layers },
    })
}

// ---- queries ----------------------------------------------------------

impl CalendarIndex {
    /// The index block of the layer with this absolute shared-overlay index.
    pub fn layer(&self, layer_index: usize) -> Option<&CalendarLayerIndex> {
        self.layers.iter().find(|layer| layer.layer_index == layer_index)
    }

    /// All unmerged index spans of one absolute layer index (empty if none).
    pub fn spans_for_layer(&self, layer_index: usize) -> &[CalendarIndexSpan] {
        self.layer(layer_index)
            .map(|layer| layer.spans.as_slice())
            .unwrap_or(&[])
    }

    /// Instances covering `dial_second` in the given absolute layer, sorted by
    /// original UTC start, then title, then identity. Each instance appears at
    /// most once even when its split spans both match; `offset_seconds` lists
    /// every distinct matched UTC offset. DATE events have no offset.
    pub fn hits<'a>(
        &self,
        instances: &'a [CalendarInstance],
        layer_index: usize,
        dial_second: u32,
    ) -> Vec<CalendarHit<'a>> {
        if dial_second >= DIAL_SECONDS_PER_WEEK {
            return Vec::new();
        }
        let Some(layer) = self.layer(layer_index) else {
            return Vec::new();
        };
        // Spans are sorted by start_second first; scan only candidates whose
        // start is already reached and apply the exact half-open end test.
        let reached = layer
            .spans
            .partition_point(|span| span.start_second <= dial_second);
        let mut matched: BTreeMap<usize, BTreeSet<i32>> = BTreeMap::new();
        for span in &layer.spans[..reached] {
            if dial_second >= span.end_second || span.instance_index >= instances.len() {
                continue;
            }
            let entry = matched.entry(span.instance_index).or_default();
            if let Some(offset) = span.offset_seconds {
                entry.insert(offset);
            }
        }
        let mut hits: Vec<CalendarHit<'a>> = matched
            .into_iter()
            .filter_map(|(instance_index, offsets)| {
                instances.get(instance_index).map(|instance| CalendarHit {
                    instance,
                    offset_seconds: offsets.into_iter().collect(),
                })
            })
            .collect();
        hits.sort_by(|left, right| compare_instances(left.instance, right.instance));
        hits
    }
}

impl CalendarProjection {
    /// The visible calendar layer whose absolute shared-overlay index is
    /// `layer_index` (the value Paper reports as `RingLayout::layer_index`).
    pub fn layer(&self, layer_index: usize) -> Option<&CalendarLayerProjection> {
        self.layers
            .iter()
            .find(|layer| layer.layer_index == layer_index)
    }

    /// Second-precision hits for an absolute shared-overlay layer index.
    /// See [`CalendarIndex::hits`].
    pub fn hits(&self, layer_index: usize, dial_second: u32) -> Vec<CalendarHit<'_>> {
        self.index.hits(&self.instances, layer_index, dial_second)
    }

    /// Same hit lookup from a clockwise-from-top angle (Paper/WeekSnapshot
    /// convention). Use this for a pointer angle on a calendar band.
    pub fn hits_at_angle(&self, layer_index: usize, angle_deg: f32) -> Vec<CalendarHit<'_>> {
        match dial_second_at_angle(angle_deg) {
            Some(second) => self.hits(layer_index, second),
            None => Vec::new(),
        }
    }
}

/// Convert a clockwise-from-top angle in degrees (Monday 00:00 = 0) to the
/// containing local dial second. The exact boundary of second `s` is
/// `s * 360 / 604800 = s / 1680` degrees. Mapping floors the exact scaled
/// angle (`degrees * 1680`), never rounds an arbitrary angle to the nearest
/// second and uses no epsilon: any f32 below a boundary stays in the previous
/// second. Non-finite angles have no second. The inverse spelling
/// [`angle_deg_at_dial_second`] returns the smallest f32 at or above the
/// exact boundary, so every one of the 604800 seconds round-trips.
pub fn dial_second_at_angle(angle_deg: f32) -> Option<u32> {
    if !angle_deg.is_finite() {
        return None;
    }
    let turns = f64::from(angle_deg).rem_euclid(360.0);
    if turns >= 360.0 {
        // A tiny negative angle can have its exact remainder round up to
        // 360.0 in f64; it still belongs to the last second, not to zero.
        return Some(DIAL_SECONDS_PER_WEEK - 1);
    }
    if turns == 0.0 {
        return Some(0);
    }
    // 604800 / 360 = 1680 exactly. Multiplication of the exact f64 value of
    // an f32 by this 11-bit integer is exact in f64 (24 + 11 < 53 bits), so
    // flooring here has no floating-point threshold jitter.
    let scaled = turns * 1680.0;
    let second = scaled.floor();
    debug_assert!(second >= 0.0 && second < f64::from(DIAL_SECONDS_PER_WEEK));
    Some(second as u32)
}

/// Canonical start angle of a local dial second, for highlighting/drawing or
/// a hit lookup: the smallest f32 angle whose exact scaled value reaches the
/// second's boundary. Most exact boundaries `s / 1680` are not f32 values, so
/// this is rounded upward to the next representable angle (at most one ULP).
/// Consequently `dial_second_at_angle(angle_deg_at_dial_second(s)) == Some(s)`
/// for every in-week second, and the previous representable f32 belongs to
/// the previous second. Out-of-week seconds have no angle.
pub fn angle_deg_at_dial_second(second: u32) -> Option<f32> {
    if second >= DIAL_SECONDS_PER_WEEK {
        return None;
    }
    let mut angle = (f64::from(second) / 1680.0) as f32;
    // `f64::from(angle) * 1680.0` is exact: the angle has at most 24
    // significand bits and 1680 has 11. Advance only when the f64 seed cast
    // rounded below the exact boundary. In practice this loop runs at most
    // once; it never applies a fixed epsilon to an arbitrary incoming angle.
    while f64::from(angle) * 1680.0 < f64::from(second) {
        angle = f32::from_bits(angle.to_bits() + 1);
    }
    Some(angle)
}

fn compare_instances(left: &CalendarInstance, right: &CalendarInstance) -> std::cmp::Ordering {
    left.event
        .start
        .cmp(&right.event.start)
        .then_with(|| left.event.title.cmp(&right.event.title))
        .then_with(|| left.layer_index.cmp(&right.layer_index))
        .then_with(|| left.id.source_index.cmp(&right.id.source_index))
}

// ---- pure week arithmetic ---------------------------------------------

fn offset_seconds_at(timezone: Tz, utc_second: i64) -> Option<i32> {
    let instant = Utc.timestamp_opt(utc_second, 0).single()?;
    Some(
        timezone
            .offset_from_utc_datetime(&instant.naive_utc())
            .fix()
            .local_minus_utc(),
    )
}

/// UTC seconds inside the week at which the IANA offset changes. The
/// verified CalendarZone already agreed every transition with Windows at
/// minute granularity; this refines the exact change second for splitting.
fn offset_transitions(timezone: Tz, week_start: i64, week_end: i64) -> Vec<i64> {
    const STEP: i64 = 60;
    let mut transitions = Vec::new();
    if week_end <= week_start {
        return transitions;
    }
    let Some(mut previous) = offset_seconds_at(timezone, week_start) else {
        return transitions;
    };
    let mut from = week_start;
    while from < week_end {
        let to = from.saturating_add(STEP).min(week_end);
        let Some(next) = offset_seconds_at(timezone, to) else {
            break;
        };
        if next != previous {
            let mut low = from;
            let mut high = to;
            while high - low > 1 {
                let middle = low + (high - low) / 2;
                match offset_seconds_at(timezone, middle) {
                    Some(offset) if offset == previous => low = middle,
                    Some(_) => high = middle,
                    None => break,
                }
            }
            if high > low {
                transitions.push(high);
            }
            previous = next;
        }
        from = to;
    }
    transitions
}

/// Smallest integer UTC second that is not earlier than `moment` (ceil).
/// Integer-second hit coordinates use `[ceil(start), ceil(end))` to preserve
/// the source half-open interval when a caller fixture has subsecond fields.
fn ceil_second(moment: DateTime<Utc>) -> i64 {
    let second = moment.timestamp();
    if moment.timestamp_subsec_nanos() != 0 {
        second.saturating_add(1)
    } else {
        second
    }
}

fn relative_dial_second(local_naive: chrono::NaiveDateTime, monday_midnight: chrono::NaiveDateTime) -> i64 {
    (local_naive - monday_midnight).num_seconds()
}

/// The accepted Google instance in the shared CalendarEvent shape used by the
/// one projection/tooltip path. The provider-typed identity stays in
/// CalendarInstanceId::event (Google event id); this value supplies only the
/// display data and the interval the common span arithmetic consumes.
fn google_instance_event(instance: &GoogleDatedInstance, zone: &CalendarZone) -> CalendarEvent {
    let (start, end, all_day, start_date, end_date) = match &instance.time {
        GoogleInstanceTime::Utc { start, end } => (*start, *end, false, None, None),
        GoogleInstanceTime::LocalDate { start_date, end_date } => {
            let start = local_date_start_utc(zone.timezone(), *start_date);
            let end = local_date_start_utc(zone.timezone(), *end_date);
            (start, end, true, Some(*start_date), Some(*end_date))
        }
    };
    CalendarEvent {
        uid: instance.event_id.as_str().to_owned(),
        recurrence_id: None,
        title: instance.title.clone(),
        location: instance.location.clone(),
        start,
        end,
        all_day,
        start_date,
        end_date,
        transparent: instance.transparent,
        tentative: instance.tentative,
    }
}

/// UTC instant of a local DATE boundary in the verified week zone. It is used
/// only for the ordering of all-day instances: their dial ranges and tooltip
/// countdown use the local calendar dates, never these UTC endpoints.
fn local_date_start_utc(timezone: Tz, date: chrono::NaiveDate) -> DateTime<Utc> {
    let naive = date
        .and_hms_opt(0, 0, 0)
        .expect("a valid date always has a midnight");
    match timezone.from_local_datetime(&naive) {
        chrono::LocalResult::Single(local) => local.with_timezone(&Utc),
        chrono::LocalResult::Ambiguous(earliest, _) => earliest.with_timezone(&Utc),
        chrono::LocalResult::None => Utc.from_utc_datetime(&naive),
    }
}

fn event_spans(
    event: &CalendarEvent,
    zone: &CalendarZone,
    monday_midnight: chrono::NaiveDateTime,
    week_start: i64,
    week_end: i64,
    transitions: &[i64],
) -> Option<Vec<CalendarDialSpan>> {
    if event.all_day {
        return all_day_spans(event, zone);
    }
    let timezone = zone.timezone();
    let start = ceil_second(event.start).max(week_start);
    let end = ceil_second(event.end).min(week_end);
    if end <= start {
        return Some(Vec::new());
    }
    let mut bounds = Vec::with_capacity(4);
    bounds.push(start);
    for &transition in transitions {
        if transition > start && transition < end {
            bounds.push(transition);
        }
    }
    bounds.push(end);
    let mut spans = Vec::with_capacity(bounds.len().saturating_sub(1));
    for pair in bounds.windows(2) {
        let (piece_start, piece_end) = (pair[0], pair[1]);
        if piece_end <= piece_start {
            continue;
        }
        let offset = offset_seconds_at(timezone, piece_start)?;
        let instant = Utc.timestamp_opt(piece_start, 0).single()?;
        let local = instant.naive_utc() + chrono::Duration::seconds(i64::from(offset));
        let raw_start = relative_dial_second(local, monday_midnight);
        let raw_end = raw_start.saturating_add(piece_end - piece_start);
        let clipped_start = raw_start.clamp(0, i64::from(DIAL_SECONDS_PER_WEEK));
        let clipped_end = raw_end.clamp(0, i64::from(DIAL_SECONDS_PER_WEEK));
        if clipped_end <= clipped_start {
            continue;
        }
        spans.push(CalendarDialSpan {
            start_second: clipped_start as u32,
            end_second: clipped_end as u32,
            offset_seconds: Some(offset),
        });
    }
    Some(spans)
}

fn all_day_spans(event: &CalendarEvent, zone: &CalendarZone) -> Option<Vec<CalendarDialSpan>> {
    let (Some(start_date), Some(end_date)) = (event.start_date, event.end_date) else {
        // A DATE event always carries calendar dates in M-CALENDAR; an
        // incomplete caller-made fixture is not guessed from UTC.
        return Some(Vec::new());
    };
    let monday = zone.calendar_week().monday();
    let start_day = (start_date - monday).num_days();
    let end_day = (end_date - monday).num_days();
    let clipped_start = start_day.clamp(0, 7);
    let clipped_end = end_day.clamp(0, 7);
    if clipped_end <= clipped_start {
        return Some(Vec::new());
    }
    Some(vec![CalendarDialSpan {
        start_second: (clipped_start * 86_400) as u32,
        end_second: (clipped_end * 86_400) as u32,
        offset_seconds: None,
    }])
}

fn minute_range_of_span(span: &CalendarDialSpan) -> (u16, u16) {
    let start = span.start_second / 60;
    let end = span.end_second.saturating_add(59) / 60;
    let end = end.min(u32::from(DIAL_MINUTES_PER_WEEK));
    (start.min(u32::from(DIAL_MINUTES_PER_WEEK)) as u16, end as u16)
}

fn merge_minute_ranges(mut ranges: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
    ranges.retain(|&(start, end)| start < end);
    ranges.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => merged.push((start, end)),
        }
    }
    merged
}
