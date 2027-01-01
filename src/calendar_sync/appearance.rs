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
//   CalendarStyle / CalendarStyleRecord - per-calendar colour and 1..=16 thickness plus its persisted provider+login+principal+href binding.
//   CalendarStyleView - one view entry keyed by the provider-typed stable collection key (no fake Google URL/ProfileId), Debug redacts the key.
//   CalendarAppearanceDraft / AppearanceCollectionDraft - dialog-owned preview draft; never saved as-is.
//   GoogleAppearanceDraft / GoogleAppearanceUpdate - the same draft/update for Google rows, tied to the transient live CalendarCollectionTarget (durable part: sub + calendarId).
//   AppearanceUpdate / CollectionAppearanceUpdate - one atomic save request for the coordinator; its google_collections are saved by the same one vault replacement.
//   WeekdaysPlacement - serde-stable spelling of Paper's two weekday placements.
// END_MODULE_MAP

use std::fmt;

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

use url::Url;
use w_clock_calendar::{validate_yandex_url, ProfileId};

use super::coordinator::{
    CalendarView, CollectionView, GoogleAccountView, GoogleCalendarView, ProfileView,
};
use super::identity::{
    CalendarAccountKey, CalendarCollectionKey, CalendarCollectionTarget, GoogleCalendarKey,
    YandexCollectionKey,
};
use super::projection::CalendarRingStyle;
use super::vault::ProfileKey;
use crate::paper::{PaperOptions, WeekdayPlacement};

/// Default calendar ring colour while no per-calendar style is saved.
pub const DEFAULT_CALENDAR_COLOR: [u8; 3] = [54, 112, 168];
/// Default calendar ring thickness at base diameter 640.
pub const DEFAULT_CALENDAR_THICKNESS: u8 = 4;
pub const MIN_CALENDAR_THICKNESS: u8 = 1;
pub const MAX_CALENDAR_THICKNESS: u8 = 16;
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
            Self::Thickness(_) => "толщина должна быть целым числом от 1 до 16",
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

/// Per-calendar colour and thickness (1..=16). The default is the former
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

    /// Stable, provider-typed owner of this validated Yandex record. Google
    /// style records are a separate storage branch (T-004) and are never
    /// accepted by this Yandex-only validator.
    pub fn owner(&self) -> Result<CalendarCollectionKey, &'static str> {
        self.validate()?;
        let principal = Url::parse(&self.principal).map_err(|_| "style principal")?;
        let href = Url::parse(&self.href).map_err(|_| "style href")?;
        let key = YandexCollectionKey::new(ProfileKey::yandex(&self.login), principal, href)
            .map_err(|_| "style principal")?;
        Ok(CalendarCollectionKey::Yandex(key))
    }
}

/// One style entry exposed in the immutable view. Its key is the stable,
/// provider-typed collection identity: Yandex keeps normalized login +
/// principal + href, Google uses verified sub + calendarId. A lookup can only
/// match the same owner; no fake URL or ProfileId exists for Google.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarStyleView {
    pub key: CalendarCollectionKey,
    pub style: CalendarStyle,
}

impl fmt::Debug for CalendarStyleView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarStyleView")
            .field("key", &self.key)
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
    /// Google rows bound to the transient live session target and to the
    /// durable calendar key; never part of the saved appearance.
    pub google_collections: Vec<GoogleAppearanceDraft>,
}

/// Dialog-owned draft of one Google calendar. The target carries the live
/// session generation it was formed against (its durable part is the Google
/// calendar key, sub + calendarId); dropping the row is the whole rollback.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleAppearanceDraft {
    pub target: CalendarCollectionTarget,
    pub visible: bool,
    pub style: CalendarStyle,
}

impl fmt::Debug for GoogleAppearanceDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAppearanceDraft")
            .field("target", &self.target)
            .field("visible", &self.visible)
            .field("style", &self.style)
            .finish()
    }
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
            .field("google_collections", &self.google_collections.len())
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
        let mut google_collections = Vec::new();
        for account in &view.google_accounts {
            for calendar in &account.calendars {
                let key = calendar.collection_key(&account.account);
                let Some(target) =
                    CalendarCollectionTarget::new(account.calendar_session(), key.clone())
                else {
                    continue;
                };
                google_collections.push(GoogleAppearanceDraft {
                    target,
                    visible: calendar.visible,
                    style: view.style_for_key(&key),
                });
            }
        }
        Self { appearance: view.appearance, collections, google_collections }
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

    /// The draft row of one Google calendar in this exact live session. A row
    /// formed before a reconnect has another generation and never matches the
    /// same stable key of the new session.
    pub fn google_row<'a>(
        &'a self,
        account: &GoogleAccountView,
        calendar: &GoogleCalendarView,
    ) -> Option<&'a GoogleAppearanceDraft> {
        let key = calendar.collection_key(&account.account);
        let target = CalendarCollectionTarget::new(account.calendar_session(), key)?;
        self.google_collections.iter().find(|row| row.target == target)
    }

    /// Mutable Google draft row of this exact live session, if it exists.
    pub fn google_row_mut<'a>(
        &'a mut self,
        account: &GoogleAccountView,
        calendar: &GoogleCalendarView,
    ) -> Option<&'a mut GoogleAppearanceDraft> {
        let key = calendar.collection_key(&account.account);
        let target = CalendarCollectionTarget::new(account.calendar_session(), key)?;
        self.google_collections.iter_mut().find(|row| row.target == target)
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
        let mut next_google = Vec::new();
        for account in &view.google_accounts {
            for calendar in &account.calendars {
                let key = calendar.collection_key(&account.account);
                let Some(target) =
                    CalendarCollectionTarget::new(account.calendar_session(), key.clone())
                else {
                    continue;
                };
                if let Some(existing) =
                    self.google_collections.iter().find(|row| row.target == target)
                {
                    next_google.push(existing.clone());
                } else {
                    next_google.push(GoogleAppearanceDraft {
                        target,
                        visible: calendar.visible,
                        style: view.style_for_key(&key),
                    });
                }
            }
        }
        let google_disappeared = self
            .google_collections
            .iter()
            .any(|old| !next_google.iter().any(|row| row.target == old.target));
        self.collections = next;
        self.google_collections = next_google;
        disappeared || google_disappeared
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
        let mut google_collections = Vec::new();
        for account in &view.google_accounts {
            let session = account.calendar_session();
            for calendar in &account.calendars {
                let key = calendar.collection_key(&account.account);
                let Some(target) = CalendarCollectionTarget::new(session.clone(), key.clone())
                else {
                    continue;
                };
                let Some(row) = self.google_collections.iter().find(|row| row.target == target)
                else {
                    continue;
                };
                if calendar.visible != row.visible || view.style_for_key(&key) != row.style {
                    google_collections.push(GoogleAppearanceUpdate {
                        target,
                        visible: row.visible,
                        style: row.style,
                    });
                }
            }
        }
        AppearanceUpdate {
            request: 0,
            appearance: self.appearance,
            collections,
            google_collections,
        }
    }

    /// True when this draft references at least one identity of the view.
    pub fn covers_any(&self, view: &CalendarView) -> bool {
        let yandex = view.profiles.iter().any(|profile| {
            profile
                .collections
                .iter()
                .any(|collection| self.row(profile, collection).is_some())
        });
        let google = view.google_accounts.iter().any(|account| {
            account
                .calendars
                .iter()
                .any(|calendar| self.google_row(account, calendar).is_some())
        });
        yandex || google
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
    /// Google collection changes of the same one atomic save. Their durable
    /// part is only the Google calendar key (verified sub + calendarId); the
    /// session generation is the transient staleness check of the coordinator.
    pub google_collections: Vec<GoogleAppearanceUpdate>,
}

/// One Google collection change inside the one atomic appearance update. The
/// target's session generation is checked against the live account by the
/// coordinator; only its Google calendar key is durable.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleAppearanceUpdate {
    pub target: CalendarCollectionTarget,
    pub visible: bool,
    pub style: CalendarStyle,
}

impl fmt::Debug for GoogleAppearanceUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAppearanceUpdate")
            .field("target", &self.target)
            .field("visible", &self.visible)
            .field("style", &self.style)
            .finish()
    }
}

impl fmt::Debug for AppearanceUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppearanceUpdate")
            .field("request", &self.request)
            .field("appearance", &self.appearance)
            .field("collections", &self.collections.len())
            .field("google_collections", &self.google_collections.len())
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
    /// True when this update carries no collection change at all (Yandex or
    /// Google). The shared appearance may still differ.
    pub fn has_no_collection_changes(&self) -> bool {
        self.collections.is_empty() && self.google_collections.is_empty()
    }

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
            && self.google_collections.iter().all(|change| {
                let CalendarAccountKey::Google(account_key) = &change.target.session.account
                else {
                    return false;
                };
                let Some(account) = view.google_account(account_key) else {
                    return false;
                };
                if !change.target.is_current(&account.calendar_session()) {
                    return false;
                }
                let CalendarCollectionKey::Google(key) = &change.target.collection else {
                    return false;
                };
                if key.account() != account_key {
                    return false;
                }
                let Some(calendar) = account
                    .calendars
                    .iter()
                    .find(|calendar| &calendar.calendar_id == key.calendar_id())
                else {
                    return false;
                };
                calendar.visible == change.visible
                    && view.style_for_key(&change.target.collection) == change.style
            })
    }
}

impl CalendarView {
    /// Saved style of a Yandex collection, or the default style. The lookup
    /// goes through the provider-typed stable key (normalized login +
    /// principal + href); a moved principal is another key and never
    /// inherits the style of the previous owner.
    pub fn style_for(&self, profile: &ProfileView, collection: &CollectionView) -> CalendarStyle {
        if profile.profile.is_none() {
            return CalendarStyle::default();
        }
        let Some(principal) = profile.principal.clone() else {
            return CalendarStyle::default();
        };
        let Ok(key) = YandexCollectionKey::new(profile.key.clone(), principal, collection.href.clone())
        else {
            return CalendarStyle::default();
        };
        self.style_for_key(&CalendarCollectionKey::Yandex(key))
    }

    /// Saved style of any provider-typed collection key, or the default
    /// style. This is the shared lookup for T-005/T-006: a Google style is
    /// found by its stable account (sub) + calendarId key and never by a
    /// fabricated Yandex URL or ProfileId.
    pub fn style_for_key(&self, key: &CalendarCollectionKey) -> CalendarStyle {
        self.styles
            .iter()
            .find(|entry| &entry.key == key)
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
                    let Ok(stable) = YandexCollectionKey::new(
                        key.clone(),
                        owner_principal.clone(),
                        collection.href.clone(),
                    ) else {
                        continue;
                    };
                    let stable = CalendarCollectionKey::Yandex(stable);
                    if let Some(entry) = styles.iter_mut().find(|entry| entry.key == stable) {
                        entry.style = row.style;
                    } else if row.style != CalendarStyle::default() {
                        styles.push(CalendarStyleView {
                            key: stable,
                            style: row.style,
                        });
                    }
                }
            }
        }
        for account in &mut view.google_accounts {
            let session = account.calendar_session();
            let account_key = account.account.clone();
            for calendar in &mut account.calendars {
                let key = CalendarCollectionKey::Google(GoogleCalendarKey::new(
                    account_key.clone(),
                    calendar.calendar_id.clone(),
                ));
                let Some(target) = CalendarCollectionTarget::new(session.clone(), key.clone())
                else {
                    continue;
                };
                let Some(row) = draft.google_collections.iter().find(|row| row.target == target)
                else {
                    continue;
                };
                calendar.visible = row.visible;
                if let Some(entry) = styles.iter_mut().find(|entry| entry.key == key) {
                    entry.style = row.style;
                } else if row.style != CalendarStyle::default() {
                    styles.push(CalendarStyleView { key, style: row.style });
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

    use super::super::coordinator::{
        GoogleAccountView, GoogleCalendarView, SnapshotView,
    };
    use super::super::google_store::GoogleAuthState;
    use super::super::identity::{
        GoogleAccountKey, GoogleCalendarId, GoogleCalendarKey, GoogleSub, SessionGeneration,
    };

    struct NoTransport;

    impl w_clock_calendar::Transport for NoTransport {
        fn send(
            &self,
            _request: &w_clock_calendar::HttpRequest,
        ) -> Result<w_clock_calendar::HttpResponse, w_clock_calendar::TransportError> {
            Err(w_clock_calendar::TransportError::Other)
        }
    }

    fn yandex_id() -> ProfileId {
        let mut store = w_clock_calendar::CalendarStore::new(std::sync::Arc::new(NoTransport));
        store.login(
            w_clock_calendar::Credentials::new("alice@example.test", "fixture-app-password").unwrap(),
        )
    }

    fn yandex_profile(id: ProfileId) -> ProfileView {
        let principal = Url::parse("https://caldav.yandex.ru/principals/alice%40example.test/").unwrap();
        let href = Url::parse("https://caldav.yandex.ru/calendars/alice%40example.test/main/").unwrap();
        ProfileView {
            key: ProfileKey::yandex("alice@example.test"),
            profile: Some(id),
            principal: Some(principal),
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
            collections: vec![CollectionView {
                href,
                display_name: None,
                selected: true,
                visible: true,
                forbidden: false,
                status: super::super::coordinator::CollectionStatus::Ready,
                last_attempt_at: None,
                last_success_at: None,
                last_success_age: None,
                error: None,
                next_attempt_at: None,
                snapshot: Some(SnapshotView {
                    fetched_at: std::time::UNIX_EPOCH,
                    events: std::sync::Arc::from(Vec::new()),
                }),
            }],
        }
    }

    fn google_account_view(sub: &str, generation: u64, ids: &[&str]) -> GoogleAccountView {
        GoogleAccountView {
            account: GoogleAccountKey::new(GoogleSub::new(sub).unwrap()),
            session: SessionGeneration::new(generation),
            calendars: ids
                .iter()
                .map(|id| GoogleCalendarView {
                    calendar_id: GoogleCalendarId::new(*id).unwrap(),
                    display_name: Some(format!("Google {id}")),
                    primary: false,
                    selected: true,
                    visible: true,
                    week: None,
                    instances: std::sync::Arc::from(Vec::new()),
                    status: super::super::coordinator::CollectionStatus::Ready,
                    last_attempt_at: None,
                    last_success_at: None,
                    last_success_age: None,
                    error: None,
                    next_attempt_at: None,
                })
                .collect(),
            auth_state: GoogleAuthState::Active,
            paused: false,
            interval_minutes: 5,
            deleting: false,
            in_flight: false,
            last_attempt_at: None,
            last_full_success: None,
            last_full_success_age: None,
            next_refresh_at: None,
            retry_after_until: None,
            error: None,
            storage_error: None,
        }
    }

    fn mixed_draft_view() -> CalendarView {
        let id = yandex_id();
        CalendarView {
            version: 9,
            sampled_at: std::time::UNIX_EPOCH,
            zone: None,
            appearance: CalendarAppearance::default(),
            styles: Vec::new(),
            appearance_receipt: None,
            profiles: vec![yandex_profile(id)],
            google_accounts: vec![google_account_view("SEGRET-SUB-A", 2, &["SEGRET-cal-main", "SEGRET-cal-other"])],
            notice: None,
        }
    }

    fn google_key(view: &CalendarView, id: &str) -> CalendarCollectionKey {
        CalendarCollectionKey::Google(GoogleCalendarKey::new(
            view.google_accounts[0].account.clone(),
            GoogleCalendarId::new(id).unwrap(),
        ))
    }

    #[test]
    fn mixed_google_and_yandex_draft_previews_and_builds_one_atomic_update() {
        let mut view = mixed_draft_view();
        let yandex_key = YandexCollectionKey::new(
            view.profiles[0].key.clone(),
            view.profiles[0].principal.clone().unwrap(),
            view.profiles[0].collections[0].href.clone(),
        )
        .unwrap();
        view.styles.push(CalendarStyleView {
            key: CalendarCollectionKey::Yandex(yandex_key),
            style: CalendarStyle::new([20, 21, 22], 3),
        });
        view.styles.push(CalendarStyleView {
            key: google_key(&view, "SEGRET-cal-main"),
            style: CalendarStyle::new([4, 5, 6], 6),
        });

        let mut draft = CalendarAppearanceDraft::from_view(&view);
        assert_eq!(draft.collections.len(), 1);
        assert_eq!(draft.google_collections.len(), 2);
        assert_eq!(draft.google_collections[0].style, CalendarStyle::new([4, 5, 6], 6));
        assert_eq!(draft.google_collections[1].style, CalendarStyle::default());
        assert!(draft.google_collections.iter().all(|row| row.target.session.generation == SessionGeneration::new(2)));

        draft.appearance = CalendarAppearance { gap: 8, weekdays: WeekdaysPlacement::Outside };
        draft.collections[0].visible = false;
        draft.collections[0].style = CalendarStyle::new([7, 7, 7], 8);
        {
            let account = &view.google_accounts[0];
            let calendar = &account.calendars[0];
            let row = draft.google_row_mut(account, calendar).expect("google draft row");
            row.visible = false;
            row.style = CalendarStyle::new([1, 2, 3], 5);
        }
        assert!(draft.google_row(&view.google_accounts[0], &view.google_accounts[0].calendars[0]).is_some());
        assert!(draft.covers_any(&view));

        let preview = view.with_appearance_draft(&draft);
        assert_eq!(preview.appearance.gap, 8);
        assert_eq!(preview.appearance.weekdays, WeekdaysPlacement::Outside);
        assert!(!preview.profiles[0].collections[0].visible);
        assert_eq!(
            preview.style_for(&preview.profiles[0], &preview.profiles[0].collections[0]),
            CalendarStyle::new([7, 7, 7], 8)
        );
        assert!(!preview.google_accounts[0].calendars[0].visible);
        assert_eq!(
            preview.style_for_key(&google_key(&view, "SEGRET-cal-main")),
            CalendarStyle::new([1, 2, 3], 5)
        );
        assert!(preview.google_accounts[0].calendars[1].visible);
        assert_eq!(
            preview.style_for_key(&google_key(&view, "SEGRET-cal-other")),
            CalendarStyle::default()
        );
        // The saved view is never mutated by building a preview.
        assert_eq!(view.appearance.gap, 2);
        assert!(view.profiles[0].collections[0].visible);
        assert_eq!(
            view.style_for(&view.profiles[0], &view.profiles[0].collections[0]),
            CalendarStyle::new([20, 21, 22], 3)
        );
        assert!(view.google_accounts[0].calendars[0].visible);
        assert_eq!(
            view.style_for_key(&google_key(&view, "SEGRET-cal-main")),
            CalendarStyle::new([4, 5, 6], 6)
        );

        let update = draft.build_update(&view);
        assert_eq!(update.appearance, draft.appearance);
        assert_eq!(update.collections.len(), 1);
        assert_eq!(update.google_collections.len(), 1);
        assert_eq!(update.google_collections[0].target.collection, google_key(&view, "SEGRET-cal-main"));
        assert!(!update.google_collections[0].visible);
        assert_eq!(update.google_collections[0].style, CalendarStyle::new([1, 2, 3], 5));
        assert!(!update.has_no_collection_changes());
        assert!(!update.matches_view(&view));
        assert!(update.matches_view(&preview));
        let debug = format!("{:?} {:?} {:?}", update, draft, update.google_collections[0]);
        for secret in ["SEGRET-SUB-A", "SEGRET-cal-main", "cal-main", "sub-A"] {
            assert!(!debug.contains(secret), "{secret} leaked through Debug: {debug}");
        }
    }

    #[test]
    fn google_draft_rows_are_transient_when_the_session_generation_changes() {
        let view = mixed_draft_view();
        let mut draft = CalendarAppearanceDraft::from_view(&view);
        assert_eq!(draft.google_collections.len(), 2);
        draft.google_collections[0].visible = false;
        draft.google_collections[0].style = CalendarStyle::new([9, 9, 9], 8);
        let update = draft.build_update(&view);
        assert_eq!(update.google_collections.len(), 1);
        assert!(update.matches_view(&view.with_appearance_draft(&draft)));

        let mut reconnected = view.clone();
        reconnected.google_accounts[0].session = SessionGeneration::new(3);
        // The whole stale draft row is skipped: it is tied to the old
        // generation, neither previewed nor included in an update.
        assert!(draft.build_update(&reconnected).google_collections.is_empty());
        assert!(!update.matches_view(&reconnected));
        let preview = reconnected.with_appearance_draft(&draft);
        assert!(preview.google_accounts[0].calendars[0].visible);
        assert_eq!(
            preview.style_for_key(&google_key(&view, "SEGRET-cal-main")),
            CalendarStyle::default()
        );
        let mut stale = draft.clone();
        assert!(stale.reconcile_with_view(&reconnected));
        assert!(stale
            .google_collections
            .iter()
            .all(|row| row.target.session.generation == SessionGeneration::new(3)));
        assert!(stale.google_collections.iter().all(|row| row.visible));
        assert!(stale.build_update(&reconnected).google_collections.is_empty());
    }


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
        assert!(CalendarStyle::new([1, 2, 3], 16).validate().is_ok());
        assert_eq!(CalendarStyle::new([1, 2, 3], 0).validate(), Err(AppearanceError::Thickness(0)));
        assert_eq!(CalendarStyle::new([1, 2, 3], 9).validate(), Ok(CalendarStyle::new([1, 2, 3], 9)));
        assert_eq!(CalendarStyle::new([1, 2, 3], 17).validate(), Err(AppearanceError::Thickness(17)));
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
        record.thickness = 17;
        assert_eq!(record.validate(), Err("style thickness"));
        record.thickness = 16;
        assert!(record.validate().is_ok());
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
