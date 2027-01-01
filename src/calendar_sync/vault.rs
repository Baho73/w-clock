//! Durable, DPAPI-protected storage for the read-only Yandex calendar state.
//!
//! M-CALENDAR-SYNC owns the one calendar file (separate from the schedule
//! list) and the in-memory CalendarStore restored from it. The file is one
//! versioned JSON envelope encrypted for the current Windows user with DPAPI
//! (CRYPTPROTECT_UI_FORBIDDEN, no machine scope). Only ciphertext is ever
//! written, first into a fresh temporary file in the same directory, then
//! swapped in with an atomic replace. There is no backup file and no rollback
//! to an older copy: a damaged file is reported, never silently overwritten.
//!
//! Per-profile settings are keyed by provider and the normalized login, never
//! by the transient ProfileId. Before a network request is started the
//! profile is durably marked unfinished in the same envelope; a successful
//! completion removes the mark in the same replacement. If a previous process
//! died with an unfinished mark, opening the vault drops the cached snapshots
//! of only that profile until every collection is checked again.
//!
//! CalendarVault is the single writer: all mutating methods take &mut self,
//! stage the change on an exact clone of the store, encrypt and replace the
//! file, and only then publish the new in-memory state. A stale ticket or a
//! failed write never publishes a new success and never lifts a 401/403 flag.

// START_MODULE_CONTRACT
//   PURPOSE: Own the calendar file and the in-memory CalendarStore restored from it; persist per-profile settings, unfinished marks and safe deletion through one DPAPI-encrypted atomic envelope.
//   SCOPE: Versioned CurrentUser DPAPI envelope, one writer with clone-staged commits, atomic replace without backup, per-profile pause/interval/unfinished state keyed by provider+login, incomplete-cycle recovery, disconnect tombstone, wrappers that persist store mutations. No network, no timers, no UI, no schedule storage.
//   DEPENDS: M-CALENDAR
//   LINKS: M-CALENDAR-SYNC, V-M-CALENDAR-SYNC, M-CALENDAR, V-M-CALENDAR
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   CalendarVault - owner of the vault path, an exclusive lock-file guard for its whole lifetime, the restored CalendarStore and per-profile settings; all mutations are persisted.
//   lock_path_for / VAULT_LOCK_SUFFIX - separate permanent single-writer lock file next to the vault.
//   ProfileKey - stable provider + normalized-login key (not ProfileId).
//   ProfileSettings - persisted paused, interval_minutes, unfinished and deleting flags of one profile.
//   VAULT_VERSION / VAULT_FILE_NAME / DEFAULT_INTERVAL_MINUTES / MIN_INTERVAL_MINUTES / MAX_INTERVAL_MINUTES - envelope and settings constants.
//   VaultError - explicit, payload-free load, DPAPI, encode, store and settings failures.
//   default_vault_path - %LOCALAPPDATA%\w-clock\calendar-vault.bin.
//   CalendarVault::open - read, decrypt, validate and recover; a missing file is an empty vault, damage is an error and never rewritten.
//   CalendarVault::login / disconnect / retry_disconnect - account lifecycle with a durable deletion tombstone.
//   CalendarVault::begin_refresh / complete / begin_discovery / complete_discovery - persisted unfinished marks and clone-staged completion.
//   CalendarVault::set_week / set_selected / set_visible / set_paused / set_interval_minutes - persisted local mutations.
// END_MODULE_MAP

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use url::Url;
use w_clock_calendar::{
    CalendarError, CalendarQueryResult, CalendarStore, CalendarWeek, Credentials,
    DiscoveryCompletion, DiscoveryTicket, ProfileId, RefreshCompletion, RefreshTicket, StoreError,
    StoreExport, Transport, YandexDiscovery,
};

use super::appearance::{AppearanceUpdate, CalendarAppearance, CalendarStyleRecord};
use super::dpapi;
use super::google_store::{GoogleState, GoogleStateRecord};

/// File name of the single calendar envelope inside the w-clock storage
/// directory. It is deliberately different from every schedule file.
pub const VAULT_FILE_NAME: &str = "calendar-vault.bin";
/// Version of the outer vault envelope. Version 2 added optional appearance
/// settings and per-calendar styles; version 3 adds the separate Google
/// branch. Older envelopes are read with their defaults and written as the
/// current version only on the first real mutation.
pub const VAULT_VERSION: u32 = 3;
/// The previous envelope version accepted for backward compatibility.
pub const LEGACY_VAULT_VERSION: u32 = 1;
/// Version 2 (appearance + Yandex styles), still accepted read-only until the
/// first needed write upgrades the envelope.
pub const LEGACY_APPEARANCE_VAULT_VERSION: u32 = 2;
/// Per-account automatic refresh interval used for a new profile.
pub const DEFAULT_INTERVAL_MINUTES: u32 = 5;
/// Lowest accepted refresh interval.
pub const MIN_INTERVAL_MINUTES: u32 = 1;
/// Highest accepted refresh interval (one day).
pub const MAX_INTERVAL_MINUTES: u32 = 24 * 60;

const PROVIDER_YANDEX: &str = "yandex";

/// Stable key of the per-profile storage state: provider plus normalized
/// (trimmed, lower-case) login. It survives re-import, which assigns fresh
/// ProfileIds. Debug never prints the login.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProfileKey {
    provider: String,
    login: String,
}

impl ProfileKey {
    /// Build a key from any provider name and login; both are trimmed and
    /// lower-cased. Lookup keys made from user input therefore match the
    /// normalized identity stored with the profile.
    pub fn new(provider: &str, login: &str) -> Self {
        Self {
            provider: provider.trim().to_lowercase(),
            login: login.trim().to_lowercase(),
        }
    }

    /// The only provider supported by this build.
    pub fn yandex(login: &str) -> Self {
        Self::new(PROVIDER_YANDEX, login)
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Normalized login, the account identity.
    pub fn login(&self) -> &str {
        &self.login
    }
}

impl fmt::Debug for ProfileKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileKey")
            .field("provider", &self.provider)
            .field("login", &"<redacted>")
            .finish()
    }
}

/// Public read-only view of the persisted per-profile settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileSettings {
    pub paused: bool,
    pub interval_minutes: u32,
    /// A network request was started for this profile and its outcome has not
    /// been fixed yet. After a reload it also means the cached snapshots of
    /// the profile were dropped and each collection must be checked again.
    pub unfinished: bool,
    /// A disconnect was requested but the final replacement has not confirmed
    /// it yet. The account is hidden and must not be started automatically;
    /// retry the deletion with retry_disconnect.
    pub deleting: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProfileMeta {
    pub(super) provider: String,
    pub(super) login: String,
    pub(super) paused: bool,
    pub(super) interval_minutes: u32,
    pub(super) unfinished: bool,
    pub(super) deleting: bool,
}

impl ProfileMeta {
    pub(super) fn new(login: &str) -> Self {
        Self {
            provider: PROVIDER_YANDEX.to_owned(),
            login: login.to_owned(),
            paused: false,
            interval_minutes: DEFAULT_INTERVAL_MINUTES,
            unfinished: false,
            deleting: false,
        }
    }

    fn settings(&self) -> ProfileSettings {
        ProfileSettings {
            paused: self.paused,
            interval_minutes: self.interval_minutes,
            unfinished: self.unfinished,
            deleting: self.deleting,
        }
    }
}

/// The one plaintext envelope that is DPAPI-protected before any write. The
/// store export is kept as the exact JSON text produced by StoreExport, so
/// its versioned validation and full numeric range are not weakened here.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultEnvelope {
    version: u32,
    store: String,
    profiles: Vec<ProfileMeta>,
    /// Absent in a version 1 envelope: the defaults (gap 2, days inside).
    #[serde(default)]
    appearance: CalendarAppearance,
    /// Per-calendar styles bound to provider+login+principal+href. Absent in
    /// version 1: an empty list.
    #[serde(default)]
    styles: Vec<CalendarStyleRecord>,
    /// Separate Google branch. Required in version 3 (an absent field is a
    /// damaged envelope, never silently an empty state). Versions 1 and 2
    /// may omit it or carry only an empty branch for compatibility.
    #[serde(default)]
    google: Option<GoogleStateRecord>,
}

#[derive(Deserialize)]
struct VersionProbe {
    version: u32,
}

/// Safe failures of the calendar vault. No variant carries a login, password,
/// URL, calendar title or any other content of the protected envelope.
#[derive(Debug)]
pub enum VaultError {
    /// Another live CalendarVault already holds the single-writer lock on
    /// this path (another w-clock instance). Nothing was read or changed.
    Locked(PathBuf),
    /// A filesystem call failed; no partial vault is published.
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    /// The validated store could not be wrapped into the envelope JSON.
    Encode,
    /// DPAPI refused to encrypt. This also covers a non-Windows build.
    DpapiEncrypt(io::Error),
    /// The file could not be decrypted: damage, a foreign file or another
    /// Windows user. The file is left exactly as it was.
    DpapiDecrypt(io::Error),
    /// The decrypted envelope is not the expected versioned JSON shape
    /// (static label names the category, never content).
    Envelope(&'static str),
    /// The outer envelope was written by a build whose version this one does
    /// not understand.
    UnsupportedVersion(u32),
    /// The embedded store export failed its own full validation.
    InvalidStore(StoreError),
    /// A calendar store operation was refused (for example a stale ticket).
    Store(StoreError),
    /// The requested refresh interval is outside the accepted range.
    InvalidInterval(u32),
    /// An appearance value is outside its accepted range or malformed.
    InvalidAppearance(&'static str),
    /// A collection named by an appearance update is no longer bound to the
    /// same profile/principal/href.
    AppearanceTarget,
    UnknownProfile,
    /// The profile has a pending deletion; retry the deletion instead.
    DeletionPending,
    /// There is no pending deletion for this profile.
    NotDeleting,
    /// A Google account (verified sub) is not present in the vault.
    UnknownGoogleAccount,
    /// The Google account has a pending deletion; retry the deletion.
    GoogleDeletionPending,
    /// There is no pending Google deletion for this account.
    GoogleNotDeleting,
    /// The Google calendar id is not present in that account.
    UnknownGoogleCalendar,
    /// The Google account needs a new interactive sign-in before any request
    /// or refresh ticket can be issued.
    GoogleLoginRequired,
    /// Tokens or a refresh answer belong to another client id or verified sub.
    GoogleTokenBinding,
    /// The Google ticket is stale, already consumed or from another vault.
    GoogleStaleTicket,
    /// A Google value was refused; the static label names only a category.
    GoogleInvalid(&'static str),
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VaultError::Locked(path) => write!(
                f,
                "Хранилище календарей уже открыто в другом экземпляре W-Clock ({}).",
                path.display()
            ),
            VaultError::Io {
                action,
                path,
                source,
            } => write!(f, "Не удалось {action} «{}»: {source}", path.display()),
            VaultError::Encode => f.write_str("Не удалось сериализовать хранилище календарей."),
            VaultError::DpapiEncrypt(error) => {
                write!(f, "DPAPI не зашифровал хранилище календарей: {error}")
            }
            VaultError::DpapiDecrypt(error) => write!(
                f,
                "Не удалось расшифровать хранилище календарей: файл повреждён или создан другим пользователем Windows ({error})."
            ),
            VaultError::Envelope(label) => {
                write!(f, "Файл хранилища календарей повреждён: {label}.")
            }
            VaultError::UnsupportedVersion(version) => write!(
                f,
                "Файл хранилища календарей имеет неподдерживаемую версию {version}."
            ),
            VaultError::InvalidStore(error) => {
                write!(f, "Сохранённые данные календарей повреждены: {error}.")
            }
            VaultError::Store(error) => write!(f, "Хранилище календарей: {error}."),
            VaultError::InvalidInterval(minutes) => write!(
                f,
                "Недопустимый интервал обновления: {minutes} мин (допустимо от {MIN_INTERVAL_MINUTES} до {MAX_INTERVAL_MINUTES})."
            ),
            VaultError::InvalidAppearance(label) => {
                write!(f, "Недопустимое оформление календаря: {label}.")
            }
            VaultError::AppearanceTarget => f.write_str(
                "Календарь для оформления не найден или сменил владельца; откройте окно календарей заново.",
            ),
            VaultError::UnknownProfile => f.write_str("Профиль календаря не найден."),
            VaultError::DeletionPending => {
                f.write_str("Удаление профиля календаря не завершено; повторите удаление.")
            }
            VaultError::NotDeleting => {
                f.write_str("Для профиля календаря нет незавершённого удаления.")
            }
            VaultError::UnknownGoogleAccount => f.write_str("Аккаунт Google не найден в хранилище."),
            VaultError::GoogleDeletionPending => {
                f.write_str("Удаление аккаунта Google не завершено; повторите удаление.")
            }
            VaultError::GoogleNotDeleting => {
                f.write_str("Для аккаунта Google нет незавершённого удаления.")
            }
            VaultError::UnknownGoogleCalendar => {
                f.write_str("Календарь Google не найден в хранилище.")
            }
            VaultError::GoogleLoginRequired => {
                f.write_str("Нужен повторный вход в аккаунт Google.")
            }
            VaultError::GoogleTokenBinding => {
                f.write_str("Токены Google относятся к другому клиенту или аккаунту.")
            }
            VaultError::GoogleStaleTicket => {
                f.write_str("Устаревший результат Google отклонён.")
            }
            VaultError::GoogleInvalid(label) => {
                write!(f, "Недопустимые данные Google: {label}.")
            }
        }
    }
}

impl std::error::Error for VaultError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            VaultError::Io { source, .. } => Some(source),
            VaultError::DpapiEncrypt(source) | VaultError::DpapiDecrypt(source) => Some(source),
            VaultError::Store(source) | VaultError::InvalidStore(source) => Some(source),
            _ => None,
        }
    }
}

impl From<StoreError> for VaultError {
    fn from(error: StoreError) -> Self {
        VaultError::Store(error)
    }
}

/// The real per-user vault path: %LOCALAPPDATA%\w-clock\calendar-vault.bin.
///
/// The directory is shared with the ring schedules but the file name is not:
/// the vault never touches schedules.json, its backup or week-arc.json.
pub fn default_vault_path() -> Option<PathBuf> {
    w_clock::storage::default_storage_dir()
        .ok()
        .map(|dir| dir.join(VAULT_FILE_NAME))
}

/// Suffix appended to the vault file name for the separate single-writer lock
/// file (calendar-vault.bin -> calendar-vault.bin.lock by default).
pub const VAULT_LOCK_SUFFIX: &str = ".lock";

/// Path of the separate single-writer lock file for a vault path. It sits in
/// the same directory but is never the replaceable vault file itself.
pub fn lock_path_for(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(VAULT_FILE_NAME);
    path.with_file_name(format!("{name}{VAULT_LOCK_SUFFIX}"))
}

/// Single writer of the encrypted calendar envelope.
///
/// The value owns an exclusive handle on a separate permanent lock file from
/// `open` until it is dropped. A second `open` of the same path fails with
/// `VaultError::Locked` before it can read anything, so two window instances
/// can never save stale state over each other (for example restore a deleted
/// profile). The replaceable vault file itself is never held open.
pub struct CalendarVault {
    path: PathBuf,
    pub(super) store: CalendarStore,
    pub(super) meta: BTreeMap<ProfileKey, ProfileMeta>,
    /// Shared Paper options. Present even without any account.
    pub(super) appearance: CalendarAppearance,
    /// Per-calendar styles bound to provider+login+principal+href.
    pub(super) styles: Vec<CalendarStyleRecord>,
    /// The separate Google branch of the same encrypted envelope.
    pub(super) google: GoogleState,
    pub(super) temp_sequence: u64,
    /// Exclusive single-writer guard; released when the vault is dropped.
    lock: File,
}

impl CalendarVault {
    /// Open (or start) the vault at path.
    ///
    /// * The exclusive single-writer lock file is opened first and held for
    ///   the whole life of the returned value (until it is dropped). A second
    ///   live open of the same path fails with `VaultError::Locked` before it
    ///   can read anything. The vault file itself is never held open.
    /// * A missing vault file is an empty vault; only the permanent empty lock
    ///   file is created. The vault file itself appears at the first persisted
    ///   change.
    /// * An existing file is decrypted with current-user DPAPI, its version is
    ///   checked, its store export is fully validated and every profile must
    ///   have exactly one matching settings entry. Any failure returns an
    ///   explicit error and leaves the file byte-for-byte untouched.
    /// * A profile marked unfinished (the previous process died between the
    ///   pre-network mark and the recorded outcome) loses its cached snapshots
    ///   in memory, and only that profile. A profile with a durable deletion
    ///   tombstone is removed from the in-memory store and listed among the
    ///   pending deletions until retry_disconnect finishes the write.
    pub fn open(
        path: impl Into<PathBuf>,
        transport: Arc<dyn Transport>,
    ) -> Result<Self, VaultError> {
        let path = path.into();
        // Single-writer guard: taken before anything is read and never on the
        // replaceable vault file (a separate permanent lock file).
        let lock = acquire_vault_lock(&path)?;
        match fs::read(&path) {
            Ok(ciphertext) => Self::from_ciphertext(path, &ciphertext, transport, lock),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self {
                path,
                store: CalendarStore::new(transport),
                meta: BTreeMap::new(),
                appearance: CalendarAppearance::default(),
                styles: Vec::new(),
                google: GoogleState::default(),
                temp_sequence: 0,
                lock,
            }),
            Err(source) => Err(VaultError::Io {
                action: "прочитать файл хранилища календарей",
                path,
                source,
            }),
        }
    }

    fn from_ciphertext(
        path: PathBuf,
        ciphertext: &[u8],
        transport: Arc<dyn Transport>,
        lock: File,
    ) -> Result<Self, VaultError> {
        let plaintext = dpapi::unprotect(ciphertext).map_err(VaultError::DpapiDecrypt)?;

        // Probe the version before the strict shape check: an envelope from a
        // newer build must be named as unsupported, not as damage.
        let probe: VersionProbe = serde_json::from_slice(&plaintext)
            .map_err(|_| VaultError::Envelope("malformed json"))?;
        if !(LEGACY_VAULT_VERSION..=VAULT_VERSION).contains(&probe.version) {
            return Err(VaultError::UnsupportedVersion(probe.version));
        }
        let version = probe.version;
        let envelope: VaultEnvelope = serde_json::from_slice(&plaintext)
            .map_err(|_| VaultError::Envelope("malformed envelope"))?;
        let appearance = envelope
            .appearance
            .validate()
            .map_err(|_| VaultError::Envelope("appearance"))?;
        let mut seen_styles = std::collections::BTreeSet::new();
        for record in &envelope.styles {
            record.validate().map_err(VaultError::Envelope)?;
            if !seen_styles.insert((
                record.provider.as_str(),
                record.login.as_str(),
                record.principal.as_str(),
                record.href.as_str(),
            )) {
                return Err(VaultError::Envelope("duplicate style"));
            }
        }

        // The Google branch is decoded with full validation; its unfinished
        // calendar loads drop only their own snapshots (read-only recovery),
        // never the token-rotation marker and never the Yandex store.
        let mut google = match (version, envelope.google) {
            (VAULT_VERSION, Some(google)) => google.into_state().map_err(VaultError::Envelope)?,
            (VAULT_VERSION, None) => {
                return Err(VaultError::Envelope("missing google branch"))
            }
            (_, Some(google)) if !google.is_empty() => {
                return Err(VaultError::Envelope("google branch in legacy envelope"))
            }
            _ => GoogleState::default(),
        };
        google.recover_after_open();

        let export = StoreExport::from_bytes(envelope.store.as_bytes())
            .map_err(VaultError::InvalidStore)?;
        let mut store =
            CalendarStore::import_state(transport, export).map_err(VaultError::InvalidStore)?;

        let mut meta = BTreeMap::new();
        for profile in envelope.profiles {
            if profile.provider != PROVIDER_YANDEX {
                return Err(VaultError::Envelope("profile provider"));
            }
            if profile.login.is_empty() || profile.login != profile.login.trim().to_lowercase() {
                return Err(VaultError::Envelope("profile login"));
            }
            if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&profile.interval_minutes) {
                return Err(VaultError::Envelope("profile interval"));
            }
            let key = ProfileKey {
                provider: profile.provider.clone(),
                login: profile.login.clone(),
            };
            if meta.insert(key, profile).is_some() {
                return Err(VaultError::Envelope("duplicate profile"));
            }
        }

        // Every store profile must have exactly one settings entry, and every
        // non-tombstone entry must name a store profile.
        let ids = store.profiles();
        let mut present = std::collections::BTreeSet::new();
        let mut logins = Vec::with_capacity(ids.len());
        for id in &ids {
            let login = store.profile_login(*id).map_err(VaultError::InvalidStore)?;
            let key = ProfileKey::yandex(login);
            match meta.get(&key) {
                Some(settings) if !settings.deleting => {
                    present.insert(key.clone());
                }
                Some(_) => {}
                None => return Err(VaultError::Envelope("store profile without settings")),
            }
            logins.push((*id, key));
        }
        if meta
            .iter()
            .any(|(key, settings)| !settings.deleting && !present.contains(key))
        {
            return Err(VaultError::Envelope("settings without store profile"));
        }

        // Recovery is read-only: the file is not rewritten here. An
        // unfinished profile loses all its snapshots; a deleting profile is
        // taken out of the store (all its tickets are stale by construction).
        let mut logout = Vec::new();
        for (id, key) in &logins {
            let settings = &meta[key];
            if settings.deleting {
                logout.push(*id);
            } else if settings.unfinished {
                store
                    .clear_snapshots(*id)
                    .map_err(VaultError::InvalidStore)?;
            }
        }
        for id in logout {
            store.logout(id);
        }
        // Stale style records (a vanished href, an old principal, a deleted
        // profile) are not applied and are not preserved by the next write.
        let styles = filter_styles_to_store(&store, envelope.styles);

        Ok(Self {
            path,
            store,
            meta,
            appearance,
            styles,
            google,
            temp_sequence: 0,
            lock,
        })
    }

    /// Where this vault is stored.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read-only access to the restored store. Mutations must go through this
    /// vault so they are persisted.
    pub fn store(&self) -> &CalendarStore {
        &self.store
    }

    /// Stable key of a live profile, if present.
    pub fn profile_key(&self, profile: ProfileId) -> Option<ProfileKey> {
        self.store
            .profile_login(profile)
            .ok()
            .map(ProfileKey::yandex)
    }

    /// Live ProfileId of a key. A deleting tombstone has none.
    pub fn profile_id(&self, key: &ProfileKey) -> Option<ProfileId> {
        for profile in self.store.profiles() {
            if let Ok(login) = self.store.profile_login(profile) {
                if ProfileKey::yandex(login) == *key {
                    return Some(profile);
                }
            }
        }
        None
    }

    /// Keys of the live profiles in store order (deleting tombstones are not
    /// included; see pending_deletions).
    pub fn profile_keys(&self) -> Vec<ProfileKey> {
        self.store
            .profiles()
            .into_iter()
            .filter_map(|profile| self.profile_key(profile))
            .collect()
    }

    /// Persisted settings of a profile, including a deletion tombstone.
    pub fn settings(&self, key: &ProfileKey) -> Option<ProfileSettings> {
        self.meta.get(key).map(ProfileMeta::settings)
    }

    /// The shared Paper options currently saved in the envelope.
    pub fn appearance(&self) -> CalendarAppearance {
        self.appearance
    }

    /// Validated per-calendar styles. Callers must still check provider,
    /// login, principal and href before applying one to a live collection.
    pub fn style_records(&self) -> &[CalendarStyleRecord] {
        &self.styles
    }

    /// Profiles whose previous network cycle was interrupted: their snapshots
    /// were dropped at open and each collection must be checked again.
    pub fn unfinished_profiles(&self) -> Vec<ProfileKey> {
        self.meta
            .iter()
            .filter(|(_, settings)| settings.unfinished && !settings.deleting)
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Profiles whose disconnect was not confirmed by the final replacement.
    pub fn pending_deletions(&self) -> Vec<ProfileKey> {
        self.meta
            .iter()
            .filter(|(_, settings)| settings.deleting)
            .map(|(key, _)| key.clone())
            .collect()
    }

    // ---- persisted local mutations ---------------------------------------

    /// Persist the pause flag. A paused profile must not be requested
    /// automatically; this vault only stores the flag, the coordinator obeys it.
    pub fn set_paused(&mut self, key: &ProfileKey, paused: bool) -> Result<(), VaultError> {
        let settings = self.settings(key).ok_or(VaultError::UnknownProfile)?;
        if settings.deleting {
            return Err(VaultError::DeletionPending);
        }
        if settings.paused == paused {
            return Ok(());
        }
        let mut meta = self.meta.clone();
        meta.get_mut(key).expect("settings were just read").paused = paused;
        self.commit(self.store.clone(), meta)
    }

    /// Persist the per-account refresh interval in minutes (1..=1440).
    pub fn set_interval_minutes(
        &mut self,
        key: &ProfileKey,
        minutes: u32,
    ) -> Result<(), VaultError> {
        if !(MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&minutes) {
            return Err(VaultError::InvalidInterval(minutes));
        }
        let settings = self.settings(key).ok_or(VaultError::UnknownProfile)?;
        if settings.deleting {
            return Err(VaultError::DeletionPending);
        }
        if settings.interval_minutes == minutes {
            return Ok(());
        }
        let mut meta = self.meta.clone();
        meta.get_mut(key).expect("settings were just read").interval_minutes = minutes;
        self.commit(self.store.clone(), meta)
    }

    /// Choose the local week for a profile and persist it.
    pub fn set_week(&mut self, profile: ProfileId, week: &CalendarWeek) -> Result<(), VaultError> {
        let mut candidate = self.store.clone();
        candidate.set_week(profile, week).map_err(VaultError::Store)?;
        self.commit(candidate, self.meta.clone())
    }

    /// Subscribe or unsubscribe a collection and persist the result.
    pub fn set_selected(
        &mut self,
        profile: ProfileId,
        href: &Url,
        selected: bool,
    ) -> Result<(), VaultError> {
        let mut candidate = self.store.clone();
        candidate
            .set_selected(profile, href, selected)
            .map_err(VaultError::Store)?;
        self.commit(candidate, self.meta.clone())
    }

    /// Change only the visibility preference and persist it.
    pub fn set_visible(
        &mut self,
        profile: ProfileId,
        href: &Url,
        visible: bool,
    ) -> Result<(), VaultError> {
        let mut candidate = self.store.clone();
        candidate
            .set_visible(profile, href, visible)
            .map_err(VaultError::Store)?;
        self.commit(candidate, self.meta.clone())
    }

    /// Apply the shared appearance and every per-calendar visibility/colour/
    /// thickness change as ONE vault replacement. A stale profile/principal/href
    /// rejects the whole update; nothing is partly saved and nothing is clamped.
    pub fn set_appearance(&mut self, update: &AppearanceUpdate) -> Result<(), VaultError> {
        update
            .appearance
            .validate()
            .map_err(|error| VaultError::InvalidAppearance(error.text()))?;
        let mut candidate = self.store.clone();
        let mut next_styles = self.styles.clone();
        let mut seen = std::collections::BTreeSet::new();
        for change in &update.collections {
            let key = self
                .profile_key(change.profile)
                .ok_or(VaultError::UnknownProfile)?;
            if self.settings(&key).is_some_and(|settings| settings.deleting) {
                return Err(VaultError::DeletionPending);
            }
            let principal = candidate
                .profile_principal(change.profile)
                .map_err(VaultError::Store)?
                .cloned()
                .ok_or(VaultError::AppearanceTarget)?;
            if change.principal.as_ref() != Some(&principal) {
                return Err(VaultError::AppearanceTarget);
            }
            let exists = candidate
                .calendars_for_view(change.profile)
                .map_err(VaultError::Store)?
                .into_iter()
                .any(|calendar| calendar.href == change.href);
            if !exists {
                return Err(VaultError::AppearanceTarget);
            }
            change
                .style
                .validate()
                .map_err(|error| VaultError::InvalidAppearance(error.text()))?;
            if !seen.insert((change.profile.get(), change.href.as_str().to_owned())) {
                return Err(VaultError::InvalidAppearance("повтор календаря"));
            }
            candidate
                .set_visible(change.profile, &change.href, change.visible)
                .map_err(VaultError::Store)?;
            // One record per login+href; a record of another principal is
            // stale and must not survive this write.
            next_styles.retain(|record| {
                !(record.provider == key.provider()
                    && record.login == key.login()
                    && (record.href == change.href.as_str()
                        || record.principal != principal.as_str()))
            });
            next_styles.push(CalendarStyleRecord {
                provider: key.provider().to_owned(),
                login: key.login().to_owned(),
                principal: principal.as_str().to_owned(),
                href: change.href.as_str().to_owned(),
                color: change.style.color,
                thickness: change.style.thickness,
            });
        }
        // The Google part of the same appearance update is staged on the same
        // candidate envelope: visibility + style only, keyed by the durable
        // Google calendar key; the transient session generation is checked by
        // the coordinator before this one atomic write is called.
        let mut google = self.google.clone();
        google.apply_appearance(&update.google_collections)?;
        sort_styles(&mut next_styles);
        // The only publish: save_state_all encrypts and atomically replaces the
        // envelope; the in-memory appearance/store/styles/google change only
        // after Ok.
        let meta = self.meta.clone();
        self.save_state_all(
            &candidate,
            &meta,
            update.appearance,
            next_styles.clone(),
            &google,
        )?;
        self.store = candidate;
        self.appearance = update.appearance;
        self.styles = next_styles;
        self.google = google;
        Ok(())
    }

    // ---- account lifecycle ------------------------------------------------

    /// Log in or refresh the access of an account and persist the change.
    ///
    /// The login is the stable identity: a second login with the same
    /// normalized address returns the same ProfileId and keeps the saved
    /// pause, interval and other settings. A profile whose deletion is pending
    /// cannot be logged in again until the deletion is retried.
    pub fn login(&mut self, credentials: Credentials) -> Result<ProfileId, VaultError> {
        let mut candidate = self.store.clone();
        let id = candidate.login(credentials);
        let login = candidate
            .profile_login(id)
            .map_err(VaultError::Store)?
            .to_owned();
        let key = ProfileKey::yandex(&login);
        if self
            .meta
            .get(&key)
            .is_some_and(|settings| settings.deleting)
        {
            return Err(VaultError::DeletionPending);
        }
        let mut meta = self.meta.clone();
        meta.entry(key).or_insert_with(|| ProfileMeta::new(&login));
        self.commit(candidate, meta)?;
        Ok(id)
    }

    /// Disconnect one account and delete only its local data.
    ///
    /// Answers are invalidated before any write: the profile is removed from
    /// the live store, so every outstanding ticket of it is stale at once.
    /// Then a durable tombstone (deleting) is written with the profile still
    /// inside the embedded store, followed by the final envelope without the
    /// profile and without its settings. Ok is returned only after that final
    /// atomic replacement. On any write failure the deletion stays pending:
    /// the profile is hidden, must not be started automatically and can be
    /// retried with retry_disconnect.
    pub fn disconnect(&mut self, key: &ProfileKey) -> Result<(), VaultError> {
        match self.meta.get(key) {
            None => return Err(VaultError::UnknownProfile),
            Some(settings) if settings.deleting => return self.retry_disconnect(key),
            Some(_) => {}
        }
        let profile = self.profile_id(key).ok_or(VaultError::UnknownProfile)?;
        let tomb_store = self.store.clone();
        let mut tomb_meta = self.meta.clone();
        let settings = tomb_meta
            .get_mut(key)
            .expect("settings were checked above");
        settings.deleting = true;
        settings.unfinished = false;

        // Invalidate answers first; do not wait for any write to succeed.
        let removed = self.store.logout(profile);
        debug_assert!(removed);

        // Phase 1: a durable tombstone that still embeds the profile data.
        if let Err(error) = self.save_state(&tomb_store, &tomb_meta) {
            self.meta = tomb_meta;
            return Err(error);
        }
        self.meta = tomb_meta;

        // Phase 2: the final envelope without the profile; confirmation only
        // after this replacement succeeded.
        self.finish_deletion(key)
    }

    /// Retry a disconnect that was left pending by a failed write.
    pub fn retry_disconnect(&mut self, key: &ProfileKey) -> Result<(), VaultError> {
        match self.meta.get(key) {
            Some(settings) if settings.deleting => self.finish_deletion(key),
            Some(_) => Err(VaultError::NotDeleting),
            None => Err(VaultError::UnknownProfile),
        }
    }

    fn finish_deletion(&mut self, key: &ProfileKey) -> Result<(), VaultError> {
        let mut meta = self.meta.clone();
        if meta.remove(key).is_none() {
            return Err(VaultError::UnknownProfile);
        }
        let store = self.store.clone();
        let next_styles = filter_styles_to_store(&store, self.styles.clone());
        self.save_state_with(&store, &meta, self.appearance, next_styles.clone())?;
        self.meta = meta;
        self.styles = next_styles;
        Ok(())
    }

    // ---- network cycle bookings ------------------------------------------

    /// Begin discovery for a profile: persist its unfinished mark, then issue
    /// the ticket. No ticket exists unless the mark reached the file.
    pub fn begin_discovery(
        &mut self,
        profile: ProfileId,
        now: SystemTime,
    ) -> Result<DiscoveryTicket, VaultError> {
        let mut candidate = self.store.clone();
        let key = self.profile_key(profile).ok_or(VaultError::UnknownProfile)?;
        if self
            .settings(&key)
            .is_some_and(|settings| settings.deleting)
        {
            return Err(VaultError::DeletionPending);
        }
        let ticket = candidate
            .begin_discovery(profile, now)
            .map_err(VaultError::Store)?;
        let mut meta = self.meta.clone();
        meta.get_mut(&key)
            .ok_or(VaultError::UnknownProfile)?
            .unfinished = true;
        self.commit(candidate, meta)?;
        Ok(ticket)
    }

    /// Begin one collection refresh: persist the profile's unfinished mark,
    /// then issue the ticket. No ticket exists unless the mark reached disk.
    pub fn begin_refresh(
        &mut self,
        profile: ProfileId,
        href: &Url,
        week: &CalendarWeek,
        now: SystemTime,
    ) -> Result<RefreshTicket, VaultError> {
        let mut candidate = self.store.clone();
        let key = self.profile_key(profile).ok_or(VaultError::UnknownProfile)?;
        if self
            .settings(&key)
            .is_some_and(|settings| settings.deleting)
        {
            return Err(VaultError::DeletionPending);
        }
        let ticket = candidate
            .begin_refresh(profile, href, week, now)
            .map_err(VaultError::Store)?;
        let mut meta = self.meta.clone();
        meta.get_mut(&key)
            .ok_or(VaultError::UnknownProfile)?
            .unfinished = true;
        self.commit(candidate, meta)?;
        Ok(ticket)
    }

    /// Apply a refresh outcome and persist it together with the cleared
    /// unfinished mark in one replacement.
    ///
    /// A stale ticket changes nothing. If the write after a successful result
    /// fails, the new success is not published: the store stays as it was and
    /// the unfinished mark stays set. If the outcome is an error (401/403,
    /// Retry-After, a transient failure) its protective effect is applied in
    /// memory even when the write fails — the forbidden data is hidden at
    /// once, the gate holds — and Ok is still not returned.
    pub fn complete(
        &mut self,
        ticket: RefreshTicket,
        outcome: Result<CalendarQueryResult, CalendarError>,
        now: SystemTime,
    ) -> Result<RefreshCompletion, VaultError> {
        let profile = ticket.profile();
        let key = match self.profile_key(profile) {
            Some(key) => key,
            None => return Err(VaultError::Store(StoreError::StaleTicket)),
        };
        let mut candidate = self.store.clone();
        let completion = candidate
            .complete(ticket, outcome, now)
            .map_err(VaultError::Store)?;
        let mut next_meta = self.meta.clone();
        match next_meta.get_mut(&key) {
            Some(settings) => settings.unfinished = false,
            None => return Err(VaultError::Envelope("settings without store profile")),
        }
        match self.save_state(&candidate, &next_meta) {
            Ok(()) => {
                self.store = candidate;
                self.meta = next_meta;
                Ok(completion)
            }
            Err(error) => {
                if matches!(&completion, RefreshCompletion::Failed { .. }) {
                    // Protective effect applies immediately; the caller gets
                    // the error and must warn that the outcome was not saved.
                    self.store = candidate;
                    self.meta = next_meta;
                }
                Err(error)
            }
        }
    }

    /// Apply a discovery outcome and persist it together with the cleared
    /// unfinished mark in one replacement. The failure rules match complete:
    /// a stale ticket changes nothing, a failed write never publishes a
    /// success, an error outcome hides/protects in memory at once.
    pub fn complete_discovery(
        &mut self,
        ticket: DiscoveryTicket,
        outcome: Result<YandexDiscovery, CalendarError>,
        now: SystemTime,
    ) -> Result<DiscoveryCompletion, VaultError> {
        let profile = ticket.profile();
        let key = match self.profile_key(profile) {
            Some(key) => key,
            None => return Err(VaultError::Store(StoreError::StaleTicket)),
        };
        let mut candidate = self.store.clone();
        let completion = candidate
            .complete_discovery(ticket, outcome, now)
            .map_err(VaultError::Store)?;
        let mut next_meta = self.meta.clone();
        match next_meta.get_mut(&key) {
            Some(settings) => settings.unfinished = false,
            None => return Err(VaultError::Envelope("settings without store profile")),
        }
        // A successful discovery may have changed the principal or dropped a
        // collection. Styles of the old owner/href are removed in the SAME
        // replacement that installs the fresh list, never inherited by href.
        let next_styles = filter_styles_to_store(&candidate, self.styles.clone());
        match self.save_state_with(&candidate, &next_meta, self.appearance, next_styles.clone()) {
            Ok(()) => {
                self.store = candidate;
                self.meta = next_meta;
                self.styles = next_styles;
                Ok(completion)
            }
            Err(error) => {
                if matches!(&completion, DiscoveryCompletion::Failed { .. }) {
                    self.store = candidate;
                    self.meta = next_meta;
                    self.styles = next_styles;
                }
                Err(error)
            }
        }
    }

    /// Repeat the write of the current in-memory state after a failed save.
    ///
    /// All mutating methods save by themselves; this is only the explicit
    /// retry after an error they returned (for example after an outcome was
    /// applied in memory when its durable write failed).
    pub fn persist(&mut self) -> Result<(), VaultError> {
        let store = self.store.clone();
        let meta = self.meta.clone();
        self.save_state(&store, &meta)
    }

    // ---- transaction and file helpers ------------------------------------

    fn commit(
        &mut self,
        candidate: CalendarStore,
        meta: BTreeMap<ProfileKey, ProfileMeta>,
    ) -> Result<(), VaultError> {
        self.save_state(&candidate, &meta)?;
        self.store = candidate;
        self.meta = meta;
        Ok(())
    }

    pub(super) fn save_state(
        &mut self,
        store: &CalendarStore,
        meta: &BTreeMap<ProfileKey, ProfileMeta>,
    ) -> Result<(), VaultError> {
        let appearance = self.appearance;
        let styles = self.styles.clone();
        self.save_state_with(store, meta, appearance, styles)
    }

    /// The one encryption/atomic-replace path for an explicit appearance and
    /// style set; the in-memory fields are not read or changed here.
    fn save_state_with(
        &mut self,
        store: &CalendarStore,
        meta: &BTreeMap<ProfileKey, ProfileMeta>,
        appearance: CalendarAppearance,
        styles: Vec<CalendarStyleRecord>,
    ) -> Result<(), VaultError> {
        let google = self.google.clone();
        self.save_state_all(store, meta, appearance, styles, &google)
    }

    /// Persist the current Yandex/appearance/styles together with an explicit
    /// Google branch. Google transactions stage their candidate state this way
    /// and publish it in memory only after the replacement succeeded.
    pub(super) fn save_with_google(&mut self, google: &GoogleState) -> Result<(), VaultError> {
        let store = self.store.clone();
        let meta = self.meta.clone();
        let appearance = self.appearance;
        let styles = self.styles.clone();
        self.save_state_all(&store, &meta, appearance, styles, google)
    }

    fn save_state_all(
        &mut self,
        store: &CalendarStore,
        meta: &BTreeMap<ProfileKey, ProfileMeta>,
        appearance: CalendarAppearance,
        styles: Vec<CalendarStyleRecord>,
        google: &GoogleState,
    ) -> Result<(), VaultError> {
        let plaintext = encode_envelope_with_google(store, meta, appearance, &styles, google)?;
        let ciphertext = dpapi::protect(&plaintext).map_err(VaultError::DpapiEncrypt)?;
        let sequence = self.temp_sequence;
        self.temp_sequence = self.temp_sequence.wrapping_add(1);
        install_ciphertext(&self.path, &ciphertext, sequence)
    }
}

fn sort_styles(styles: &mut Vec<CalendarStyleRecord>) {
    styles.sort_by(|left, right| {
        (
            left.provider.as_str(),
            left.login.as_str(),
            left.principal.as_str(),
            left.href.as_str(),
        )
            .cmp(&(
                right.provider.as_str(),
                right.login.as_str(),
                right.principal.as_str(),
                right.href.as_str(),
            ))
    });
    styles.dedup_by(|left, right| {
        left.provider == right.provider
            && left.login == right.login
            && left.principal == right.principal
            && left.href == right.href
    });
}

/// Keep only styles whose full identity is still live in this store: the
/// same provider+login, this exact principal and an existing collection href.
fn filter_styles_to_store(
    store: &CalendarStore,
    styles: Vec<CalendarStyleRecord>,
) -> Vec<CalendarStyleRecord> {
    let mut out = Vec::new();
    for id in store.profiles() {
        let Ok(login) = store.profile_login(id) else { continue };
        let key = ProfileKey::yandex(login);
        let Ok(Some(principal)) = store.profile_principal(id) else { continue };
        let Ok(calendars) = store.calendars_for_view(id) else { continue };
        for record in &styles {
            if record.provider == key.provider()
                && record.login == key.login()
                && record.principal == principal.as_str()
                && calendars
                    .iter()
                    .any(|calendar| calendar.href.as_str() == record.href)
            {
                out.push(record.clone());
            }
        }
    }
    sort_styles(&mut out);
    out
}

/// Serialize the versioned envelope for the DPAPI layer. Must stay private:
/// its bytes contain credentials and calendar text.
pub(super) fn encode_envelope(
    store: &CalendarStore,
    meta: &BTreeMap<ProfileKey, ProfileMeta>,
    appearance: CalendarAppearance,
    styles: &[CalendarStyleRecord],
) -> Result<Vec<u8>, VaultError> {
    encode_envelope_with_google(
        store,
        meta,
        appearance,
        styles,
        &GoogleState::default(),
    )
}

/// Encode the complete version 3 envelope with the Google branch.
pub(super) fn encode_envelope_with_google(
    store: &CalendarStore,
    meta: &BTreeMap<ProfileKey, ProfileMeta>,
    appearance: CalendarAppearance,
    styles: &[CalendarStyleRecord],
    google: &GoogleState,
) -> Result<Vec<u8>, VaultError> {
    let store_export = store.export_state();
    let store_text = String::from_utf8(store_export.to_bytes()).map_err(|_| VaultError::Encode)?;
    let google_record = google.to_record().map_err(VaultError::GoogleInvalid)?;
    let envelope = VaultEnvelope {
        version: VAULT_VERSION,
        store: store_text,
        profiles: meta.values().cloned().collect(),
        appearance,
        styles: styles.to_vec(),
        google: Some(google_record),
    };
    serde_json::to_vec(&envelope).map_err(|_| VaultError::Encode)
}

/// Take the exclusive single-writer guard for a vault path.
///
/// The guard is a separate permanent empty file in the vault directory, opened
/// with share_mode(0), so no second handle in this or another process can open
/// it while the CalendarVault is alive. It is taken before the vault file is
/// read and released when the vault is dropped. The replaceable vault file
/// itself is never held open.
fn acquire_vault_lock(path: &Path) -> Result<File, VaultError> {
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).map_err(|source| VaultError::Io {
        action: "создать каталог хранилища календарей",
        path: dir.to_path_buf(),
        source,
    })?;
    let lock_path = lock_path_for(path);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    match options.open(&lock_path) {
        Ok(file) => Ok(file),
        Err(source) if is_lock_contention(&source) => Err(VaultError::Locked(lock_path)),
        Err(source) => Err(VaultError::Io {
            action: "открыть файл блокировки хранилища календарей",
            path: lock_path,
            source,
        }),
    }
}

#[cfg(windows)]
fn is_lock_contention(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32) | Some(33))
}

#[cfg(not(windows))]
fn is_lock_contention(_error: &io::Error) -> bool {
    false
}

/// Encrypt-to-temp then atomically replace path. No backup is written.
fn install_ciphertext(path: &Path, ciphertext: &[u8], sequence: u64) -> Result<(), VaultError> {
    let temp_path = write_temp_ciphertext(path, ciphertext, sequence)?;
    match commit_temp(&temp_path, path) {
        Ok(()) => Ok(()),
        Err(source) => {
            let _ = fs::remove_file(&temp_path);
            Err(VaultError::Io {
                action: "заменить файл хранилища календарей",
                path: path.to_path_buf(),
                source,
            })
        }
    }
}

/// Write ciphertext into a fresh create_new temporary file next to the
/// target, flush it to disk and close the handle. The caller supplies bytes
/// that were already encrypted; no plaintext ever reaches this function.
pub(super) fn write_temp_ciphertext(
    path: &Path,
    ciphertext: &[u8],
    sequence: u64,
) -> Result<PathBuf, VaultError> {
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).map_err(|source| VaultError::Io {
        action: "создать каталог хранилища календарей",
        path: dir.to_path_buf(),
        source,
    })?;

    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("calendar-vault.bin");
    let mut last_collision = None;
    let mut created = None;
    for attempt in 0..16u64 {
        let temp_path = dir.join(format!(
            "{file_name}.{}.{}.tmp",
            std::process::id(),
            sequence.wrapping_add(attempt)
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => {
                created = Some((temp_path, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
            }
            Err(source) => {
                return Err(VaultError::Io {
                    action: "создать временный файл хранилища календарей",
                    path: temp_path,
                    source,
                })
            }
        }
    }
    let Some((temp_path, mut file)) = created else {
        return Err(VaultError::Io {
            action: "создать временный файл хранилища календарей",
            path: dir.to_path_buf(),
            source: last_collision.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::AlreadyExists, "temporary name collision")
            }),
        });
    };

    if let Err(source) = file.write_all(ciphertext).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&temp_path);
        return Err(VaultError::Io {
            action: "записать временный файл хранилища календарей",
            path: temp_path,
            source,
        });
    }
    drop(file);
    Ok(temp_path)
}

/// Delay budget between attempts to repeat the very same atomic replace
/// after a transient Windows sharing/access error. The total is 90 ms, which
/// stays under the 100 ms bound; only the storage thread waits (no UI, no
/// message pump, no other file operation in between).
pub(super) const REPLACE_RETRY_DELAYS_MS: [u64; 3] = [10, 25, 55];

/// Windows errors for which repeating the identical atomic replace is safe:
/// access denied (5), sharing violation (32) and lock violation (33). The
/// target is not deleted and no rights are bypassed; the same already closed
/// and flushed temp file is passed to the same MoveFileExW call again. Any
/// other error (including a permanent one of these three) is returned as is.
fn is_transient_replace_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5) | Some(32) | Some(33))
}

/// Retry only the supplied atomic-replace attempt for the recognised
/// transient Windows errors, at most over the bounded delay budget. The
/// closure must perform the same single operation each time (same closed
/// temp file, same target). The error of the last attempt is returned
/// unchanged; there is no retry for any other error.
pub(super) fn retry_transient_replace<F, S>(mut attempt: F, mut wait: S) -> io::Result<()>
where
    F: FnMut() -> io::Result<()>,
    S: FnMut(Duration),
{
    let mut retry = 0usize;
    loop {
        match attempt() {
            Ok(()) => return Ok(()),
            Err(error) => {
                if retry < REPLACE_RETRY_DELAYS_MS.len() && is_transient_replace_error(&error) {
                    wait(Duration::from_millis(REPLACE_RETRY_DELAYS_MS[retry]));
                    retry += 1;
                } else {
                    return Err(error);
                }
            }
        }
    }
}

/// Same-directory rename over the previous envelope, with no backup
/// argument: the old ciphertext is not kept as a reserve. The temporary file
/// was fully written and flushed and the rename replaces the target in one
/// filesystem operation, so a reader sees the old or the new envelope only.
///
/// A transient Windows sharing/access error is repeated on the same closed
/// temp file within the small bounded delay budget; a permanent error is
/// returned after that budget unchanged.
#[cfg(windows)]
fn commit_temp(temp: &Path, target: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temp_w = wide_path(temp);
    let target_w = wide_path(target);
    retry_transient_replace(
        || {
            let ok = unsafe {
                MoveFileExW(
                    temp_w.as_ptr(),
                    target_w.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        },
        std::thread::sleep,
    )
}

#[cfg(not(windows))]
fn commit_temp(temp: &Path, target: &Path) -> io::Result<()> {
    fs::rename(temp, target)
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}
