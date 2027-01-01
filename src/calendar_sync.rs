//! M-CALENDAR-SYNC: durable encrypted calendar storage owned by the window binary.
//!
//! The module is a private module of the W-Clock executable (it is not part
//! of the w_clock library, so it cannot be used without the Windows shell's
//! windows-sys dependency). The "vault" submodule is the single durable
//! writer of the encrypted envelope; the "coordinator" submodule is the one
//! non-UI owner of that vault, with independent network workers, one operation
//! per profile and the immutable last view for the window. The "zone"
//! submodule resolves the verified local week. main.rs declares the module
//! but window integration is a later task.
//!
//! The whole persistent calendar state is one versioned envelope, separate
//! from the ring schedules, encrypted with Windows DPAPI for the current user
//! before it is written to a temporary file and atomically swapped in without
//! a backup. See the "vault" submodule for the API and its guarantees.

#![allow(dead_code)]

// START_MODULE_CONTRACT
//   PURPOSE: Provide the DPAPI-protected, single-writer storage boundary for the read-only Yandex calendar state (M-CALENDAR store, per-profile settings, unfinished marks, disconnect tombstone) and the separate Google account branch inside the same envelope (bound tokens, calendars, styles, per-week snapshots, separate token-rotation and calendar-load markers).
//   SCOPE: Private module of the w-clock binary: exclusive single-writer lock-file guard held from open to drop, windows-sys DPAPI CurrentUser with UI_FORBIDDEN, one versioned envelope (v3 with the Google branch; v1/v2 read without rewrite and migrated only on write), encrypted temp file, atomic replace without backup, stable provider+login keys, recovery after unfinished cycles. No network, timers, UI or schedule storage.
//   DEPENDS: M-CALENDAR
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarVault - single writer: holds the exclusive lock file from open to drop, restores CalendarStore from the encrypted envelope and persists every mutation.
//   ProfileKey / ProfileSettings - stable provider+login key and per-profile persisted flags.
//   VaultError - explicit failures without secrets.
//   default_vault_path - %LOCALAPPDATA%\w-clock\calendar-vault.bin, separate from schedules.
//   lock_path_for / VAULT_LOCK_SUFFIX - separate permanent single-writer lock file next to the vault.
//   VAULT_VERSION / VAULT_FILE_NAME / interval constants - envelope and settings constants.
//   coordinator::CalendarCoordinator - single non-UI owner of the vault: command mailbox, independent network workers, retry rules and immutable view.
//   coordinator::CalendarView - immutable last view (Yandex profiles with bound principal, per-collection status/visibility/style, shared appearance, attempt/success/error/next attempt, events for the verified week) plus the minimal synthetic Google branch (GoogleAccountView/GoogleCalendarView/GoogleDatedInstance: session, keys, labels, selection/visibility, week, event.id instances).
//   identity - provider-typed stable keys (Yandex ProfileKey; Google sub+calendarId, clientId+sub token binding), ephemeral SessionGeneration/CalendarSession and CalendarCollectionTarget for command/draft addressing and staleness.
//   google_store - Google branch of the same DPAPI envelope: GoogleTokenSet::from_stored/GoogleBoundTokens tokens bound to clientId+sub, Google calendars/styles/selection, per-calendar snapshots keyed by week/zone/boundaries, pause/interval/last full success, durable token-rotation marker and separate unfinished calendar-load marker.
//   appearance - shared gap/weekdays values, per-calendar colour/thickness styles bound to the provider-typed stable collection key (CalendarStyleView.key), preview draft overlay and the one atomic appearance update.
//   coordinator::backoff_minutes / rate_limit_deadline - 1..60 minute account backoff, never earlier than Retry-After.
//   projection::project_view - CalendarView + verified CalendarZone of one version -> neutral shared-stack Paper layers plus a separate second-precision instance index.
//   projection::CalendarProjection - view/zone versions, absolute overlay layer indexes, unmerged per-instance spans and hit/angle helpers; styles are caller input, no storage.
//   window::CalendarWindow - window-side bridge: async vault/transport/coordinator start, coalesced pointer-free PostMessage, bounded-mailbox retry, synchronous close; default_calendar_style is the fallback for a style-less collection.
//   tooltip::target_at_physical - displayed Paper layout + displayed projection + physical frame side -> calendar layer index and dial second.
//   tooltip::build_tooltip - all matching instances at that second as sanitised rows (times, repeats offsets, start/end countdown), paged text and scroll helpers.
// END_MODULE_MAP

pub mod appearance;
pub mod coordinator;
mod dpapi;
pub mod google_store;
pub mod identity;
pub mod projection;
pub mod tooltip;
pub mod window;
pub mod zone;
mod vault;

#[allow(unused_imports)]
pub use appearance::{
    next_appearance_request, AppearanceCollectionDraft, AppearanceError, AppearanceReceipt,
    AppearanceUpdate, CalendarAppearance, CalendarAppearanceDraft, CalendarStyle,
    CalendarStyleRecord, CalendarStyleView, CollectionAppearanceUpdate,
    GoogleAppearanceDraft, GoogleAppearanceUpdate, WeekdaysPlacement, DEFAULT_CALENDAR_COLOR,
    DEFAULT_CALENDAR_THICKNESS, DEFAULT_RING_GAP, MAX_CALENDAR_THICKNESS, MAX_RING_GAP,
    MIN_CALENDAR_THICKNESS, MIN_RING_GAP,
};
#[allow(unused_imports)]
pub use vault::{
    default_vault_path, lock_path_for, CalendarVault, ProfileKey, ProfileSettings, VaultError,
    DEFAULT_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES, MIN_INTERVAL_MINUTES, VAULT_FILE_NAME,
    VAULT_LOCK_SUFFIX, VAULT_VERSION,
};
#[allow(unused_imports)]
pub use identity::{
    CalendarAccountKey, CalendarCollectionKey, CalendarCollectionTarget, CalendarProvider,
    CalendarSession, GoogleAccountKey,
    GoogleCalendarId, GoogleCalendarKey, GoogleClientId, GoogleEventId, GoogleSub,
    GoogleTokenBinding, IdentityError, SessionGeneration, YandexCollectionKey,
};

#[cfg(test)]
mod coordinator_tests;
#[cfg(test)]
mod google_coordinator_tests;
#[cfg(test)]
mod google_store_tests;
#[cfg(test)]
mod identity_tests;
#[cfg(test)]
mod projection_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tooltip_tests;
#[cfg(test)]
mod zone_tests;
#[cfg(test)]
mod acceptance_tests;
