//! Provider identities, stable keys and ephemeral live-session generations.
//!
//! The Yandex calendar keeps its existing stable key: provider + normalized
//! login ([`ProfileKey`]) and its existing URL validation. Google identities
//! are deliberately different types: the verified `sub` and the `calendarId`
//! are opaque, case-sensitive strings that are never trimmed, lower-cased or
//! otherwise normalized. A Google `clientId` binds OAuth tokens, not the
//! calendar identity: re-authorizing the same account through another client
//! keeps its stable account/calendar keys.
//!
//! A [`SessionGeneration`] is the ephemeral part of a live account: it is
//! created again after a reconnect, is never persisted and is never part of
//! a stable key. It only lets a consumer reject a late result, command or
//! draft that was formed against an older session with the same stable key.
//! Two providers can have equal numeric generations or equal textual ids;
//! the typed variants keep them apart.

// START_MODULE_CONTRACT
//   PURPOSE: Provider-typed stable keys for Yandex and Google calendars plus the ephemeral session generation that separates live sessions from persisted identities.
//   SCOPE: Pure identity values: provider tag, opaque Google sub/calendarId/clientId/eventId, stable account/collection/token keys, session generation and live-session comparison. No network, storage, clock, UI, CalDAV change or Google implementation.
//   DEPENDS: M-CALENDAR-SYNC (ProfileKey), M-CALENDAR (validate_yandex_url)
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarProvider - the two provider tags; `as_str` gives their stable spelling.
//   GoogleSub / GoogleCalendarId / GoogleClientId / GoogleEventId - opaque, case-sensitive Google identifiers (empty rejected, never normalized, Debug redacted).
//   GoogleAccountKey - stable provider=Google account key: the verified sub.
//   GoogleCalendarKey - stable Google calendar key: account (sub) + calendarId.
//   GoogleTokenBinding - clientId + sub: the stable key that binds OAuth tokens (not the calendar key).
//   CalendarAccountKey - typed Yandex(ProfileKey) | Google(GoogleAccountKey) account key.
//   YandexCollectionKey / CalendarCollectionKey - typed collection identity; Yandex keeps its validated principal+href, Google uses account+calendarId.
//   SessionGeneration - ephemeral generation, never persisted, not part of any stable key.
//   CalendarSession - live account key + generation; `is_current` rejects stale results, commands and drafts.
//   IdentityError - safe validation failure without a payload.
// END_MODULE_MAP

use std::fmt;

use serde::{Deserialize, Serialize};
use url::Url;
use w_clock_calendar::validate_yandex_url;

use super::vault::ProfileKey;

/// Stable provider spelling of a Yandex account.
pub const PROVIDER_YANDEX: &str = "yandex";
/// Stable provider spelling of a Google account.
pub const PROVIDER_GOOGLE: &str = "google";

/// The two calendar providers of the shared view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CalendarProvider {
    Yandex,
    Google,
}

impl CalendarProvider {
    /// Stable spelling for keys and diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yandex => PROVIDER_YANDEX,
            Self::Google => PROVIDER_GOOGLE,
        }
    }
}

/// Why an opaque identity value or a provider key was refused. The error
/// never repeats the rejected value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityError {
    /// An opaque Google identifier was empty.
    Empty,
    /// A Yandex key named another provider or a Yandex principal/href did not pass the existing validation.
    YandexUrl,
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("empty Google identifier"),
            Self::YandexUrl => f.write_str("invalid Yandex calendar URL"),
        }
    }
}

impl std::error::Error for IdentityError {}

macro_rules! google_identifier {
    ($name:ident, $label:literal) => {
        #[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Keep the value exactly as supplied: Google identifiers are
            /// opaque and case-sensitive. Only the empty value is refused.
            pub fn new(value: impl Into<String>) -> Result<Self, IdentityError> {
                let value = value.into();
                if value.is_empty() {
                    return Err(IdentityError::Empty);
                }
                Ok(Self(value))
            }

            /// The exact stored value, without any transformation.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_tuple($label).field(&"<redacted>").finish()
            }
        }
    };
}

google_identifier!(GoogleSub, "GoogleSub");
google_identifier!(GoogleCalendarId, "GoogleCalendarId");
google_identifier!(GoogleClientId, "GoogleClientId");
google_identifier!(GoogleEventId, "GoogleEventId");

/// Stable Google account key: the verified `sub` from the UserInfo answer.
/// It never contains the email address or the OAuth client.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GoogleAccountKey {
    sub: GoogleSub,
}

impl GoogleAccountKey {
    pub fn new(sub: GoogleSub) -> Self {
        Self { sub }
    }

    pub fn sub(&self) -> &GoogleSub {
        &self.sub
    }

    pub fn provider(&self) -> CalendarProvider {
        CalendarProvider::Google
    }
}

impl fmt::Debug for GoogleAccountKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAccountKey")
            .field("sub", &"<redacted>")
            .finish()
    }
}

/// Stable product key of one Google calendar: provider (the type), the
/// verified account `sub` and the opaque `calendarId`. Case matters in both
/// parts; the OAuth `clientId` is deliberately not part of this key.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GoogleCalendarKey {
    account: GoogleAccountKey,
    calendar_id: GoogleCalendarId,
}

impl GoogleCalendarKey {
    pub fn new(account: GoogleAccountKey, calendar_id: GoogleCalendarId) -> Self {
        Self { account, calendar_id }
    }

    pub fn account(&self) -> &GoogleAccountKey {
        &self.account
    }

    /// Owned copy of the stable account key (the sub).
    pub fn account_key(&self) -> GoogleAccountKey {
        self.account.clone()
    }

    pub fn calendar_id(&self) -> &GoogleCalendarId {
        &self.calendar_id
    }

    pub fn provider(&self) -> CalendarProvider {
        CalendarProvider::Google
    }
}

impl fmt::Debug for GoogleCalendarKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleCalendarKey")
            .field("account", &self.account)
            .field("calendar_id", &"<redacted>")
            .finish()
    }
}

/// Key that binds Google OAuth tokens: the client id plus the verified sub.
/// Tokens are never reused for another client or another sub. Re-authorizing
/// the same sub through another client keeps its stable account/calendar key.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GoogleTokenBinding {
    client_id: GoogleClientId,
    sub: GoogleSub,
}

impl GoogleTokenBinding {
    pub fn new(client_id: GoogleClientId, sub: GoogleSub) -> Self {
        Self { client_id, sub }
    }

    pub fn client_id(&self) -> &GoogleClientId {
        &self.client_id
    }

    pub fn sub(&self) -> &GoogleSub {
        &self.sub
    }

    pub fn account_key(&self) -> GoogleAccountKey {
        GoogleAccountKey::new(self.sub.clone())
    }
}

impl fmt::Debug for GoogleTokenBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleTokenBinding")
            .field("client_id", &"<redacted>")
            .field("sub", &"<redacted>")
            .finish()
    }
}

/// Stable account identity of either provider. Each variant keeps its own
/// key rules: Yandex normalizes its login, Google preserves the opaque sub.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CalendarAccountKey {
    Yandex(ProfileKey),
    Google(GoogleAccountKey),
}

impl CalendarAccountKey {
    pub fn provider(&self) -> CalendarProvider {
        match self {
            Self::Yandex(_) => CalendarProvider::Yandex,
            Self::Google(_) => CalendarProvider::Google,
        }
    }

    pub fn as_yandex(&self) -> Option<&ProfileKey> {
        match self {
            Self::Yandex(key) => Some(key),
            Self::Google(_) => None,
        }
    }

    pub fn as_google(&self) -> Option<&GoogleAccountKey> {
        match self {
            Self::Google(key) => Some(key),
            Self::Yandex(_) => None,
        }
    }
}

impl fmt::Debug for CalendarAccountKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Yandex(key) => f.debug_tuple("CalendarAccountKey::Yandex").field(key).finish(),
            Self::Google(key) => f.debug_tuple("CalendarAccountKey::Google").field(key).finish(),
        }
    }
}

/// Stable Yandex collection identity used by styles: the normalized login key,
/// the discovered principal URL and the collection href. Both URLs keep the
/// existing Yandex validation.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct YandexCollectionKey {
    pub account: ProfileKey,
    pub principal: Url,
    pub href: Url,
}

impl YandexCollectionKey {
    pub fn new(account: ProfileKey, principal: Url, href: Url) -> Result<Self, IdentityError> {
        if account.provider() != PROVIDER_YANDEX {
            return Err(IdentityError::YandexUrl);
        }
        if validate_yandex_url(&principal).is_err() || validate_yandex_url(&href).is_err() {
            return Err(IdentityError::YandexUrl);
        }
        Ok(Self { account, principal, href })
    }
}

impl fmt::Debug for YandexCollectionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("YandexCollectionKey")
            .field("account", &self.account)
            .field("principal", &"<redacted>")
            .field("href", &"<redacted>")
            .finish()
    }
}

/// Stable identity of one calendar collection of either provider. It is the
/// key of a style/visibility binding and survives restart and reconnect.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum CalendarCollectionKey {
    Yandex(YandexCollectionKey),
    Google(GoogleCalendarKey),
}

impl CalendarCollectionKey {
    pub fn provider(&self) -> CalendarProvider {
        match self {
            Self::Yandex(_) => CalendarProvider::Yandex,
            Self::Google(_) => CalendarProvider::Google,
        }
    }

    pub fn account(&self) -> CalendarAccountKey {
        match self {
            Self::Yandex(key) => CalendarAccountKey::Yandex(key.account.clone()),
            Self::Google(key) => CalendarAccountKey::Google(key.account().clone()),
        }
    }
}

impl fmt::Debug for CalendarCollectionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Yandex(key) => f.debug_tuple("CalendarCollectionKey::Yandex").field(key).finish(),
            Self::Google(key) => f.debug_tuple("CalendarCollectionKey::Google").field(key).finish(),
        }
    }
}

/// Ephemeral generation of one live account session. It is created again on
/// every login/reconnect, is never persisted and is never part of a stable
/// key. It only separates the current session from late answers and drafts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionGeneration(u64);

impl SessionGeneration {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// One live account session: the stable account key plus the generation of
/// the current login. Commands, results and drafts are formed against one
/// such value; `is_current` rejects anything from a previous generation
/// (including the same account after a reconnect) without changing the
/// stable key or any persisted data.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CalendarSession {
    pub account: CalendarAccountKey,
    pub generation: SessionGeneration,
}

impl CalendarSession {
    pub fn new(account: CalendarAccountKey, generation: SessionGeneration) -> Self {
        Self { account, generation }
    }

    /// True only for the same stable account and the same live generation.
    pub fn is_current(&self, current: &CalendarSession) -> bool {
        self.account == current.account && self.generation == current.generation
    }
}

impl fmt::Debug for CalendarSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarSession")
            .field("account", &self.account)
            .field("generation", &self.generation)
            .finish()
    }
}

/// Address of a collection-scoped command or draft: the live account session
/// it was formed against plus the provider-typed stable collection key. The
/// stable key alone is not enough - after a reconnect the same key belongs to
/// a new generation, so the old address is stale.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CalendarCollectionTarget {
    pub session: CalendarSession,
    pub collection: CalendarCollectionKey,
}

impl CalendarCollectionTarget {
    /// Build a target only when the collection belongs to the session's
    /// account; a collection of another account is never addressable.
    pub fn new(
        session: CalendarSession,
        collection: CalendarCollectionKey,
    ) -> Option<Self> {
        (collection.account() == session.account).then_some(Self { session, collection })
    }

    /// True only for the same stable account and the same live generation.
    /// An old command or draft after a reconnect (equal key, older
    /// generation) is rejected; the stable key itself never changes.
    pub fn is_current(&self, current: &CalendarSession) -> bool {
        self.collection.account() == current.account && self.session.is_current(current)
    }
}

impl fmt::Debug for CalendarCollectionTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CalendarCollectionTarget")
            .field("session", &self.session)
            .field("collection", &self.collection)
            .finish()
    }
}