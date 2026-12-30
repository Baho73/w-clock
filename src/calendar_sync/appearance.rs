//! T-009 appearance settings for calendar rings: shared Paper options and
//! per-calendar colour/thickness bound to provider, login, principal and href.
//!
//! Pure value types only: this module never stores, renders, sends a command
//! or touches the network. The vault persists these values, the coordinator
//! publishes an immutable view, the dialog edits a draft and main.rs turns
//! the draft into renderer options without mutating the coordinator state.

// START_MODULE_CONTRACT
//   PURPOSE: Shared appearance values and per-calendar style bindings for T-009: defaults, validation, immutable view lookup, draft overlay and the single atomic appearance update.
//   SCOPE: Pure values and lookups only. No storage, no clock, no network, no UI, no tooltip and no schedule state.
//   DEPENDS: M-CALENDAR-SYNC (coordinator view), M-PAPER (options), M-CALENDAR
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-PAPER
// END_MODULE_CONTRACT

// START_MODULE_MAP
//   CalendarAppearance - shared gap (0..=8, default 2) and Inside/Outside weekday placement.
//   CalendarStyle / CalendarStyleRecord - per-calendar colour and 1..=8 thickness plus its persisted provider+login+principal+href binding.
//   CalendarStyleView - one view entry with the exact principal binding, Debug redacts addresses.
//   CalendarAppearanceDraft / AppearanceCollectionDraft - dialog-owned preview draft; never saved as-is.
//   AppearanceUpdate / CollectionAppearanceUpdate - one atomic save request for the coordinator.
//   WeekdaysPlacement - serde-stable spelling of Paper's two weekday placements.
// END_MODULE_MAP

use std::fmt;

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

use url::Url;
use w_clock_calendar::{validate_yandex_url, ProfileId};

use super::coordinator::{CalendarView, CollectionView, ProfileView};
use super::projection::CalendarRingStyle;
use super::vault::ProfileKey;
use crate::paper::{PaperOptions, WeekdayPlacement};

/// Default calendar ring colour while no per-calendar style is saved.
pub const DEFAULT_CALENDAR_COLOR: [u8; 3] = [54, 112, 168];
/// Default calendar ring thickness at base diameter 640.
pub const DEFAULT_CALENDAR_THICKNESS: u8 = 4;
pub const MIN_CALENDAR_THICKNESS: u8 = 1;
pub const MAX_CALENDAR_THICKNESS: u8 = 8;
/// Shared ring gap range and default, in design units at diameter 640.
pub const MIN_RING_GAP: u8 = 0;
pub const MAX_RING_GAP: u8 = 8;
pub const DEFAULT_RING_GAP: u8 = 2;

/// Where the weekday captions are drawn. The serde spelling is lowercase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeekdaysPlacement {
    Inside,
    Outside,
}

impl Default for WeekdaysPlacement {
    fn default() -> Self {
        Self::Inside
    }
}

impl WeekdaysPlacement {
    pub fn is_outside(self) -> bool {
        self == Self::Outside
    }

    pub fn paper(self) -> WeekdayPlacement {
        match self {
            Self::Inside => WeekdayPlacement::Inside,
            Self::Outside => WeekdayPlacement::Outside,
        }
    }
}

/// Shared Paper settings stored once for the whole calendar view. They exist
/// even when there are no accounts: the defaults are gap 2 and days inside.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CalendarAppearance {
    /// 0..=8 design units between adjacent non-empty visible rings.
    pub gap: u8,
    pub weekdays: WeekdaysPlacement,
}

impl fmt::Debug for CalendarAppearance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarAppearance")
            .field("gap", &self.gap)
            .field("weekdays", &self.weekdays)
            .finish()
    }
}

impl Default for CalendarAppearance {
    fn default() -> Self {
        Self {
            gap: DEFAULT_RING_GAP,
            weekdays: WeekdaysPlacement::Inside,
        }
    }
}

/// Safe explanation of an invalid appearance value (never a payload).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppearanceError {
    Gap(u8),
    Thickness(u8),
}

impl AppearanceError {
    pub fn text(self) -> &'static str {
        match self {
            Self::Gap(_) => "зазор должен быть целым числом от 0 до 8",
            Self::Thickness(_) => "толщина должна быть целым числом от 1 до 8",
        }
    }
}

impl fmt::Display for AppearanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text())
    }
}

impl std::error::Error for AppearanceError {}

impl CalendarAppearance {
    /// Validate the accepted range; values are never clamped or compressed.
    pub fn validate(self) -> Result<Self, AppearanceError> {
        if !(MIN_RING_GAP..=MAX_RING_GAP).contains(&self.gap) {
            return Err(AppearanceError::Gap(self.gap));
        }
        Ok(self)
    }

    /// Paper receives the same shared parameters for every render path.
    pub fn paper_options(self) -> PaperOptions {
        PaperOptions::new(self.gap, self.weekdays.paper())
    }
}

/// Per-calendar colour and thickness (1..=8). The default is the former
/// single provisional calendar style, so old views look unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarStyle {
    pub color: [u8; 3],
    pub thickness: u8,
}

impl Default for CalendarStyle {
    fn default() -> Self {
        Self {
            color: DEFAULT_CALENDAR_COLOR,
            thickness: DEFAULT_CALENDAR_THICKNESS,
        }
    }
}

impl CalendarStyle {
    pub const fn new(color: [u8; 3], thickness: u8) -> Self {
        Self { color, thickness }
    }

    pub fn validate(self) -> Result<Self, AppearanceError> {
        if !(MIN_CALENDAR_THICKNESS..=MAX_CALENDAR_THICKNESS).contains(&self.thickness) {
            return Err(AppearanceError::Thickness(self.thickness));
        }
        Ok(self)
    }
}

impl From<CalendarStyle> for CalendarRingStyle {
    fn from(style: CalendarStyle) -> Self {
        Self::new(style.color, style.thickness)
    }
}

/// Persisted per-calendar style: the complete identity is the key. The URLs
/// are stored as their exact canonical `Url::as_str()` text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarStyleRecord {
    pub provider: String,
    pub login: String,
    pub principal: String,
    pub href: String,
    pub color: [u8; 3],
    pub thickness: u8,
}

impl fmt::Debug for CalendarStyleRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarStyleRecord")
            .field("provider", &self.provider)
            .field("login", &"<redacted>")
            .field("principal", &"<redacted>")
            .field("href", &"<redacted>")
            .field("color", &self.color)
            .field("thickness", &self.thickness)
            .finish()
    }
}

impl CalendarStyleRecord {
    /// Validate the shape and normalised identity of a persisted record.
    /// The message is a static category label and never repeats its value.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.provider != "yandex" {
            return Err("style provider");
        }
        if self.login.is_empty() || self.login != self.login.trim().to_lowercase() {
            return Err("style login");
        }
        let principal = Url::parse(&self.principal).map_err(|_| "style principal")?;
        validate_yandex_url(&principal).map_err(|_| "style principal")?;
        if principal.as_str() != self.principal {
            return Err("style principal");
        }
        let href = Url::parse(&self.href).map_err(|_| "style href")?;
        validate_yandex_url(&href).map_err(|_| "style href")?;
        if href.as_str() != self.href {
            return Err("style href");
        }
        CalendarStyle { color: self.color, thickness: self.thickness }
            .validate()
            .map_err(|_| "style thickness")?;
        Ok(())
    }

    pub fn style(&self) -> CalendarStyle {
        CalendarStyle { color: self.color, thickness: self.thickness }
    }
}

/// One style entry exposed in the immutable view. Its principal is carried
/// explicitly so a lookup can only match the same owner.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarStyleView {
    pub profile: ProfileId,
    pub principal: Url,
    pub href: Url,
    pub style: CalendarStyle,
}

impl fmt::Debug for CalendarStyleView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarStyleView")
            .field("profile", &self.profile)
            .field("principal", &"<redacted>")
            .field("href", &"<redacted>")
            .field("style", &self.style)
            .finish()
    }
}

/// Dialog-owned appearance draft. It overlays one fresh immutable view and is
/// never the saved state; dropping it is the whole rollback.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarAppearanceDraft {
    pub appearance: CalendarAppearance,
    pub collections: Vec<AppearanceCollectionDraft>,
}

/// Draft values of one collection, tied to the exact live owner identity.
/// `profile` is the current in-memory ProfileId: after a disconnect and the
/// same account logging in again (a fresh ProfileId) an old draft row must not
/// apply to the new id, even when key/principal/href are equal. It is NOT part
/// of the persisted style record (on disk the stable key stays provider+login+
/// principal+href).
#[derive(Clone, PartialEq, Eq)]
pub struct AppearanceCollectionDraft {
    pub profile: Option<ProfileId>,
    pub key: ProfileKey,
    pub principal: Option<Url>,
    pub href: Url,
    pub visible: bool,
    pub style: CalendarStyle,
}

impl fmt::Debug for CalendarAppearanceDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarAppearanceDraft")
            .field("appearance", &self.appearance)
            .field("collections", &self.collections.len())
            .finish()
    }
}

impl fmt::Debug for AppearanceCollectionDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppearanceCollectionDraft")
            .field("profile", &self.profile)
            .field("key", &self.key)
            .field("principal", &"<redacted>")
            .field("href", &"<redacted>")
            .field("visible", &self.visible)
            .field("style", &self.style)
            .finish()
    }
}

impl CalendarAppearanceDraft {
    /// Start a draft from the immutable saved view: every collection gets a
    /// row, including collections that are hidden (visibility false).
    pub fn from_view(view: &CalendarView) -> Self {
        let mut collections = Vec::new();
        for profile in &view.profiles {
            for collection in &profile.collections {
                collections.push(AppearanceCollectionDraft {
                    profile: profile.profile,
                    key: profile.key.clone(),
                    principal: profile.principal.clone(),
                    href: collection.href.clone(),
                    visible: collection.visible,
                    style: view.style_for(profile, collection),
                });
            }
        }
        Self { appearance: view.appearance, collections }
    }

    /// Find the draft row for a collection in this exact view identity.
    pub fn row<'a>(&'a self, profile: &ProfileView, collection: &CollectionView) -> Option<&'a AppearanceCollectionDraft> {
        self.collections.iter().find(|row| {
            row.profile == profile.profile
                && row.key == profile.key
                && row.principal == profile.principal
                && row.href == collection.href
        })
    }

    /// Find the mutable draft row for a collection in this exact view identity.
    pub fn row_mut<'a>(&'a mut self, profile: &ProfileView, collection: &CollectionView) -> Option<&'a mut AppearanceCollectionDraft> {
        self.collections.iter_mut().find(|row| {
            row.profile == profile.profile
                && row.key == profile.key
                && row.principal == profile.principal
                && row.href == collection.href
        })
    }

    /// Keep the draft aligned with the fresh view without losing edits: a
    /// vanished identity is dropped (a changed principal or ProfileId is a
    /// new identity), a new collection gets its saved values, existing rows
    /// keep the draft. Returns true when at least one old row disappeared; a
    /// caller uses that to drop a preview copy that no longer matches.
    pub fn reconcile_with_view(&mut self, view: &CalendarView) -> bool {
        let mut next = Vec::new();
        for profile in &view.profiles {
            for collection in &profile.collections {
                if let Some(existing) = self.row(profile, collection) {
                    next.push(existing.clone());
                } else {
                    next.push(AppearanceCollectionDraft {
                        profile: profile.profile,
                        key: profile.key.clone(),
                        principal: profile.principal.clone(),
                        href: collection.href.clone(),
                        visible: collection.visible,
                        style: view.style_for(profile, collection),
                    });
                }
            }
        }
        let disappeared = self.collections.iter().any(|old| {
            !next.iter().any(|row| {
                row.profile == old.profile
                    && row.key == old.key
                    && row.principal == old.principal
                    && row.href == old.href
            })
        });
        self.collections = next;
        disappeared
    }

    /// Build the one atomic update: the shared appearance plus only the
    /// collections whose draft differs from this fresh view. Rows whose
    /// identity is no longer in the view are stale and are skipped here;
    /// reconcile_with_view drops them on the next refresh.
    pub fn build_update(&self, view: &CalendarView) -> AppearanceUpdate {
        let mut collections = Vec::new();
        for profile in &view.profiles {
            let Some(id) = profile.profile else { continue };
            for collection in &profile.collections {
                let Some(row) = self.row(profile, collection) else { continue };
                let same = collection.visible == row.visible
                    && view.style_for(profile, collection) == row.style;
                if !same {
                    collections.push(CollectionAppearanceUpdate {
                        profile: id,
                        principal: profile.principal.clone(),
                        href: collection.href.clone(),
                        visible: row.visible,
                        style: row.style,
                    });
                }
            }
        }
        AppearanceUpdate { request: 0, appearance: self.appearance, collections }
    }

    /// True when this draft references at least one identity of the view.
    pub fn covers_any(&self, view: &CalendarView) -> bool {
        view.profiles.iter().any(|profile| {
            profile
                .collections
                .iter()
                .any(|collection| self.row(profile, collection).is_some())
        })
    }
}

/// One collection change inside an appearance update.
#[derive(Clone, PartialEq, Eq)]
pub struct CollectionAppearanceUpdate {
    pub profile: ProfileId,
    pub principal: Option<Url>,
    pub href: Url,
    pub visible: bool,
    pub style: CalendarStyle,
}

impl fmt::Debug for CollectionAppearanceUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectionAppearanceUpdate")
            .field("profile", &self.profile)
            .field("principal", &"<redacted>")
            .field("href", &"<redacted>")
            .field("visible", &self.visible)
            .field("style", &self.style)
            .finish()
    }
}

/// One atomic save request for coordinator/vault.
#[derive(Clone, PartialEq, Eq)]
pub struct AppearanceUpdate {
    /// Scalar id of this exact atomic command; the coordinator's receipt
    /// repeats it through later view publications. Never derived from a clock
    /// and never printed with any payload.
    pub request: u64,
    pub appearance: CalendarAppearance,
    pub collections: Vec<CollectionAppearanceUpdate>,
}

impl fmt::Debug for AppearanceUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppearanceUpdate")
            .field("request", &self.request)
            .field("appearance", &self.appearance)
            .field("collections", &self.collections.len())
            .finish()
    }
}

static NEXT_APPEARANCE_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Allocate a process-unique request id for one appearance command. This is a
/// scalar receipt key, never time-based and never containing user data.
pub fn next_appearance_request() -> u64 {
    NEXT_APPEARANCE_REQUEST.fetch_add(1, Ordering::Relaxed).max(1)
}

/// The coordinator's durable-for-the-process receipt of one appearance command.
/// It stays in every later CalendarView publication until another appearance
/// command replaces it. `outcome` is the safe vault error text on refusal.
#[derive(Clone, PartialEq, Eq)]
pub struct AppearanceReceipt {
    pub request: u64,
    pub outcome: Result<(), String>,
}

impl fmt::Debug for AppearanceReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppearanceReceipt")
            .field("request", &self.request)
            .field("ok", &self.outcome.is_ok())
            .finish()
    }
}

impl AppearanceUpdate {
    /// A save is confirmed only when the immutable view, produced after the
    /// vault write, carries exactly these values for the same identities.
    /// Final command confirmation uses AppearanceReceipt instead: it also
    /// survives later publications that change these collections.
    pub fn matches_view(&self, view: &CalendarView) -> bool {
        if view.appearance != self.appearance {
            return false;
        }
        self.collections.iter().all(|change| {
            let Some(profile) = view.profile(change.profile) else { return false };
            if profile.principal != change.principal {
                return false;
            }
            let Some(collection) = profile.collections.iter().find(|c| c.href == change.href) else {
                return false;
            };
            collection.visible == change.visible
                && view.style_for(profile, collection) == change.style
        })
    }
}

impl CalendarView {
    /// Saved style of a collection, or the default style. The lookup requires
    /// the profile id, its bound principal and the href to match; a moved
    /// principal therefore never inherits the style of the previous owner.
    pub fn style_for(&self, profile: &ProfileView, collection: &CollectionView) -> CalendarStyle {
        let Some(id) = profile.profile else { return CalendarStyle::default() };
        let Some(principal) = profile.principal.as_ref() else { return CalendarStyle::default() };
        self.styles
            .iter()
            .find(|entry| {
                entry.profile == id && entry.href == collection.href && &entry.principal == principal
            })
            .map(|entry| entry.style)
            .unwrap_or_default()
    }

    /// Build the preview view: same coordinator view version and data, but
    /// with the draft's shared options, visibility and styles. The receiver is
    /// never mutated and no store, cache or networking state is touched.
    pub fn with_appearance_draft(&self, draft: &CalendarAppearanceDraft) -> CalendarView {
        let mut view = self.clone();
        view.appearance = draft.appearance;
        let mut styles = view.styles.clone();
        for profile in &mut view.profiles {
            let Some(id) = profile.profile else { continue };
            let key = profile.key.clone();
            let principal = profile.principal.clone();
            for collection in &mut profile.collections {
                let Some(row) = draft.collections.iter().find(|row| {
                    row.profile == Some(id)
                        && row.key == key
                        && row.principal == principal
                        && row.href == collection.href
                }) else {
                    continue;
                };
                collection.visible = row.visible;
                if let (Some(owner), Some(owner_principal)) = (principal.as_ref(), row.principal.as_ref()) {
                    if owner_principal != owner {
                        continue;
                    }
                    if let Some(entry) = styles.iter_mut().find(|entry| {
                        entry.profile == id
                            && entry.href == collection.href
                            && &entry.principal == owner_principal
                    }) {
                        entry.style = row.style;
                    } else if row.style != CalendarStyle::default() {
                        styles.push(CalendarStyleView {
                            profile: id,
                            principal: owner_principal.clone(),
                            href: collection.href.clone(),
                            style: row.style,
                        });
                    }
                }
            }
        }
        view.styles = styles;
        view
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn defaults_are_gap_two_inside_and_the_plain_blue_thickness_four() {
        let appearance = CalendarAppearance::default();
        assert_eq!(appearance.gap, 2);
        assert_eq!(appearance.weekdays, WeekdaysPlacement::Inside);
        let options = appearance.paper_options();
        assert_eq!(options.gap, 2);
        assert_eq!(options.weekdays, WeekdayPlacement::Inside);
        let style = CalendarStyle::default();
        assert_eq!(style.color, DEFAULT_CALENDAR_COLOR);
        assert_eq!(style.thickness, 4);
    }

    #[test]
    fn validation_refuses_gap_and_thickness_outside_their_ranges() {
        assert!(CalendarAppearance { gap: 0, weekdays: WeekdaysPlacement::Outside }.validate().is_ok());
        assert!(CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Inside }.validate().is_ok());
        assert_eq!(CalendarAppearance { gap: 9, weekdays: WeekdaysPlacement::Inside }.validate(), Err(AppearanceError::Gap(9)));
        assert_eq!(CalendarAppearance { gap: 255, weekdays: WeekdaysPlacement::Inside }.validate(), Err(AppearanceError::Gap(255)));
        assert!(CalendarStyle::new([1, 2, 3], 1).validate().is_ok());
        assert!(CalendarStyle::new([1, 2, 3], 8).validate().is_ok());
        assert_eq!(CalendarStyle::new([1, 2, 3], 0).validate(), Err(AppearanceError::Thickness(0)));
        assert_eq!(CalendarStyle::new([1, 2, 3], 9).validate(), Err(AppearanceError::Thickness(9)));
    }

    #[test]
    fn appearance_serde_round_trips_both_weekday_placements() {
        for weekdays in [WeekdaysPlacement::Inside, WeekdaysPlacement::Outside] {
            let value = CalendarAppearance { gap: 8, weekdays };
            let text = serde_json::to_string(&value).unwrap();
            assert_eq!(serde_json::from_str::<CalendarAppearance>(&text).unwrap(), value);
        }
        assert_eq!(
            serde_json::from_str::<CalendarAppearance>("{\"gap\":2}").unwrap(),
            CalendarAppearance::default()
        );
    }

    #[test]
    fn style_record_validation_rejects_a_foreign_or_unnormalised_identity() {
        let mut record = valid_record();
        assert!(record.validate().is_ok());
        record.provider = "google".to_owned();
        assert_eq!(record.validate(), Err("style provider"));
        let mut record = valid_record();
        record.login = "Alice@Example.Test".to_owned();
        assert_eq!(record.validate(), Err("style login"));
        let mut record = valid_record();
        record.principal = "https://evil.example/principals/a/".to_owned();
        assert_eq!(record.validate(), Err("style principal"));
        let mut record = valid_record();
        record.href = "http://caldav.yandex.ru/calendars/a/".to_owned();
        assert_eq!(record.validate(), Err("style href"));
        let mut record = valid_record();
        record.thickness = 9;
        assert_eq!(record.validate(), Err("style thickness"));
    }

    fn valid_record() -> CalendarStyleRecord {
        CalendarStyleRecord {
            provider: "yandex".to_owned(),
            login: "alice@example.test".to_owned(),
            principal: "https://caldav.yandex.ru/principals/alice%40example.test/".to_owned(),
            href: "https://caldav.yandex.ru/calendars/alice%40example.test/main/".to_owned(),
            color: [1, 2, 3],
            thickness: 8,
        }
    }
}
