//! Desktop OAuth client configuration, loaded only when the user asks to
//! connect Google. The path is chosen explicitly by the dialog button and
//! remembered (only the absolute path, never a JSON copy) under the local
//! Windows profile. The legacy `W_CLOCK_GOOGLE_CLIENT_FILE` variable is still
//! honoured when no path was remembered; an explicit remembered path wins.
//! No credential is embedded in the repository and no demo resource is used.
//! Only the `installed` (Desktop) JSON shape is accepted; its endpoint fields
//! are ignored because the OAuth endpoints are fixed in `oauth`.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Deserialize;

use crate::calendar_sync::identity::GoogleClientId;

/// Environment variable holding the path to a Google OAuth Desktop client JSON.
pub const GOOGLE_CLIENT_CONFIG_ENV: &str = "W_CLOCK_GOOGLE_CLIENT_FILE";
/// File under %LOCALAPPDATA%\\w-clock that remembers ONLY the absolute JSON
/// path chosen through the explicit dialog button. The JSON is never copied.
pub const GOOGLE_CLIENT_PATH_FILE_NAME: &str = "google-client-path.json";
const MAX_CLIENT_CONFIG_BYTES: usize = 64 * 1024;
const MAX_REMEMBERED_PATH_BYTES: usize = 16 * 1024;
const MAX_CLIENT_PATH_CHARS: usize = 4096;
static REMEMBER_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Validated Desktop-client credentials. `Debug` redacts both values.
#[derive(Clone)]
pub struct GoogleClientConfig {
    client_id: GoogleClientId,
    client_secret: String,
}

impl GoogleClientConfig {
    /// Parse the official Desktop-client JSON (`{"installed": {...}}`).
    pub fn from_json_str(json: &str) -> Result<Self, GoogleClientConfigError> {
        Self::from_json_bytes(json.as_bytes())
    }

    /// Parse a bounded UTF-8 Desktop-client JSON document.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, GoogleClientConfigError> {
        if bytes.len() > MAX_CLIENT_CONFIG_BYTES {
            return Err(GoogleClientConfigError::TooLarge);
        }
        let file: ClientFile =
            serde_json::from_slice(bytes).map_err(|_| GoogleClientConfigError::InvalidJson)?;
        let installed = file
            .installed
            .ok_or(GoogleClientConfigError::NotDesktopClient)?;
        let client_id = installed.client_id.unwrap_or_default();
        if client_id.is_empty() {
            return Err(GoogleClientConfigError::MissingClientId);
        }
        let client_id =
            GoogleClientId::new(client_id).map_err(|_| GoogleClientConfigError::MissingClientId)?;
        let client_secret = installed.client_secret.unwrap_or_default();
        if client_secret.is_empty() {
            return Err(GoogleClientConfigError::MissingClientSecret);
        }
        Ok(Self {
            client_id,
            client_secret,
        })
    }

    /// Read the legacy `W_CLOCK_GOOGLE_CLIENT_FILE` now (never at module load).
    /// Used only as a fallback when no path was remembered by the dialog's
    /// explicit «Выбрать JSON клиента…» button. A missing variable or an
    /// unreadable file is a plain, content-free configuration error; it never
    /// affects the Yandex calendar path.
    pub fn load_from_env() -> Result<Self, GoogleClientConfigError> {
        Self::load_from_env_value(std::env::var_os(GOOGLE_CLIENT_CONFIG_ENV))
    }

    pub(super) fn load_from_env_value(
        value: Option<OsString>,
    ) -> Result<Self, GoogleClientConfigError> {
        let Some(value) = value else {
            return Err(GoogleClientConfigError::MissingEnv);
        };
        if value.is_empty() {
            return Err(GoogleClientConfigError::MissingEnv);
        }
        // The legacy variable is a path too: the same local-path safety rule
        // applies, and a bad path never asks for an environment change.
        let path = validate_client_path(Path::new(&value))
            .map_err(|_| GoogleClientConfigError::UnsafePath)?;
        Self::load_from_path(&path)
    }

    /// Production loader for the lazy Google adapter. An explicitly chosen,
    /// remembered path is preferred; the legacy environment variable is used
    /// only when no path was saved. Reading happens on every first use, so a
    /// freshly selected JSON works for the first login without a restart.
    /// A corrupt remembered path is an error (not a silent env fallback).
    pub fn load_configured() -> Result<Self, GoogleClientConfigError> {
        let dir = w_clock::storage::default_storage_dir().ok();
        Self::load_configured_from(dir.as_deref(), std::env::var_os(GOOGLE_CLIENT_CONFIG_ENV))
    }

    /// Injectable core of load_configured: tests pass an isolated directory
    /// and env value, never the real profile or the process environment.
    pub(crate) fn load_configured_from(
        dir: Option<&Path>,
        env_value: Option<OsString>,
    ) -> Result<Self, GoogleClientConfigError> {
        if let Some(dir) = dir {
            match read_remembered_path(dir) {
                Ok(Some(path)) => return Self::load_from_path(&path),
                Ok(None) => {}
                Err(()) => return Err(GoogleClientConfigError::SavedPathInvalid),
            }
        }
        Self::load_from_env_value(env_value)
    }

    /// Load and validate one explicit Desktop-client JSON path. The read
    /// itself is bounded: at most `MAX_CLIENT_CONFIG_BYTES + 1` bytes are read,
    /// so an oversized file is refused without pulling it into memory.
    pub fn load_from_path(path: &Path) -> Result<Self, GoogleClientConfigError> {
        let file = fs::File::open(path).map_err(|_| GoogleClientConfigError::Unreadable)?;
        let mut bytes = Vec::new();
        file.take((MAX_CLIENT_CONFIG_BYTES as u64) + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| GoogleClientConfigError::Unreadable)?;
        if bytes.len() > MAX_CLIENT_CONFIG_BYTES {
            return Err(GoogleClientConfigError::TooLarge);
        }
        Self::from_json_bytes(&bytes)
    }

    /// The opaque OAuth client id; it also binds stored Google tokens.
    pub fn client_id(&self) -> &GoogleClientId {
        &self.client_id
    }

    /// The Desktop client secret. Kept crate-internal and never printed.
    pub(super) fn client_secret(&self) -> &str {
        &self.client_secret
    }
}

/// Validate a path a user selected for the Desktop JSON: it must be an
/// absolute local drive path on Windows. UNC shares, device/verbatim
/// namespaces and DOS device names (CON, NUL, COM1..9, ...) are refused.
/// Returns the path unchanged on success. Pure apart from no I/O at all.
pub(crate) fn validate_client_path(
    path: &Path,
) -> Result<PathBuf, GoogleClientSetupError> {
    let text = path.to_str().ok_or(GoogleClientSetupError::NotUnicode)?;
    if text.is_empty() {
        return Err(GoogleClientSetupError::NotAbsolute);
    }
    if text.len() > MAX_CLIENT_PATH_CHARS {
        return Err(GoogleClientSetupError::TooLong);
    }
    if text.chars().any(|ch| ch == '\0') {
        return Err(GoogleClientSetupError::NotLocal);
    }
    if !path.is_absolute() {
        return Err(GoogleClientSetupError::NotAbsolute);
    }
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Err(GoogleClientSetupError::NotAbsolute);
    };
    match prefix.kind() {
        Prefix::Disk(_) => {}
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return Err(GoogleClientSetupError::Unc),
        Prefix::DeviceNS(_) | Prefix::Verbatim(_) | Prefix::VerbatimDisk(_) => {
            return Err(GoogleClientSetupError::Device)
        }
    }
    if !matches!(components.next(), Some(Component::RootDir)) {
        return Err(GoogleClientSetupError::NotLocal);
    }
    for component in components {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or(GoogleClientSetupError::NotUnicode)?;
                if part.ends_with('.') || part.ends_with(' ') {
                    return Err(GoogleClientSetupError::Device);
                }
                if is_reserved_device_name(part) {
                    return Err(GoogleClientSetupError::Device);
                }
            }
            // `..` and `.` elements make the remembered path ambiguous;
            // the native picker returns a normal absolute path anyway.
            Component::CurDir | Component::ParentDir => {
                return Err(GoogleClientSetupError::NotLocal)
            }
            _ => return Err(GoogleClientSetupError::NotLocal),
        }
    }
    Ok(path.to_path_buf())
}

fn is_reserved_device_name(part: &str) -> bool {
    let stem = part
        .trim_end_matches([' ', '.'])
        .split('.')
        .next()
        .unwrap_or(part)
        .to_ascii_uppercase();
    match stem.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            let bytes = stem.as_bytes();
            (bytes.starts_with(b"COM") || bytes.starts_with(b"LPT"))
                && bytes.len() == 4
                && (b'1'..=b'9').contains(&bytes[3])
        }
    }
}

/// Read the remembered path from one isolated directory. Only the bounded
/// pointer file is read; the JSON itself is not touched here.
fn read_remembered_path(dir: &Path) -> Result<Option<PathBuf>, ()> {
    let file_path = dir.join(GOOGLE_CLIENT_PATH_FILE_NAME);
    let file = match fs::File::open(&file_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let mut bytes = Vec::new();
    file.take((MAX_REMEMBERED_PATH_BYTES as u64) + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() > MAX_REMEMBERED_PATH_BYTES {
        return Err(());
    }
    let text: String = serde_json::from_slice(&bytes).map_err(|_| ())?;
    let path = validate_client_path(Path::new(&text)).map_err(|_| ())?;
    Ok(Some(path))
}

/// Remember the user's selected Desktop JSON path in the local Windows
/// profile (never the repository): validate the absolute local path, parse
/// the JSON as a Desktop client (bounded), then atomically replace the
/// pointer file. Cancellation is handled before this call; any error here
/// leaves the previous remembered path untouched.
pub fn save_desktop_client_path(selected: &Path) -> Result<(), GoogleClientSetupError> {
    let dir = w_clock::storage::default_storage_dir()
        .map_err(|_| GoogleClientSetupError::NoProfileDirectory)?;
    save_desktop_client_path_in(&dir, selected)
}

pub(crate) fn save_desktop_client_path_in(
    dir: &Path,
    selected: &Path,
) -> Result<(), GoogleClientSetupError> {
    let path = validate_client_path(selected)?;
    GoogleClientConfig::load_from_path(&path).map_err(GoogleClientSetupError::Config)?;
    let text = path.to_str().ok_or(GoogleClientSetupError::NotUnicode)?;
    let bytes = serde_json::to_vec(text).map_err(|_| GoogleClientSetupError::WriteFailed)?;
    write_remembered_path(dir, &bytes)
}

fn write_remembered_path(dir: &Path, bytes: &[u8]) -> Result<(), GoogleClientSetupError> {
    fs::create_dir_all(dir).map_err(|_| GoogleClientSetupError::WriteFailed)?;
    let sequence = REMEMBER_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temp = dir.join(format!(
        ".google-client-path.{}.{}.tmp",
        std::process::id(),
        sequence
    ));
    let final_path = dir.join(GOOGLE_CLIENT_PATH_FILE_NAME);
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &final_path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(GoogleClientSetupError::WriteFailed);
    }
    Ok(())
}

impl fmt::Debug for GoogleClientConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GoogleClientConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish()
    }
}

#[derive(Deserialize)]
struct ClientFile {
    #[serde(default)]
    installed: Option<InstalledClient>,
}

#[derive(Deserialize)]
struct InstalledClient {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
}

/// Safe configuration failure: no path, secret or file content is included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleClientConfigError {
    MissingEnv,
    Unreadable,
    TooLarge,
    InvalidJson,
    NotDesktopClient,
    MissingClientId,
    MissingClientSecret,
    /// The remembered pointer file itself is corrupt or has an unsafe path.
    SavedPathInvalid,
    /// The legacy environment value is not an absolute local drive path.
    UnsafePath,
}

impl fmt::Display for GoogleClientConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEnv => formatter.write_str(
                "Google не настроен: JSON клиента OAuth Desktop ещё не выбран. Нажмите «Выбрать JSON клиента…» на странице Google, выберите файл, затем нажмите «Подключить Google…». Яндекс работает без этой настройки.",
            ),
            Self::Unreadable => formatter.write_str(
                "Google не настроен: не удалось прочитать выбранный JSON клиента Desktop. Нажмите «Выбрать JSON клиента…» и выберите файл заново.",
            ),
            Self::TooLarge => {
                formatter.write_str(
                    "Google не настроен: JSON клиента Desktop слишком большой. Выберите другой файл кнопкой «Выбрать JSON клиента…».",
                )
            }
            Self::InvalidJson => formatter.write_str(
                "Google не настроен: выбранный файл не является корректным JSON. Нажмите «Выбрать JSON клиента…» и выберите JSON OAuth-клиента Desktop.",
            ),
            Self::NotDesktopClient => formatter.write_str(
                "Google не настроен: нужен JSON OAuth-клиента Desktop (раздел installed), а не веб-клиента. Нажмите «Выбрать JSON клиента…» и выберите другой файл.",
            ),
            Self::MissingClientId => {
                formatter.write_str(
                    "Google не настроен: в JSON клиента Desktop нет client_id. Нажмите «Выбрать JSON клиента…» и выберите другой файл.",
                )
            }
            Self::MissingClientSecret => {
                formatter.write_str(
                    "Google не настроен: в JSON клиента Desktop нет client_secret. Нажмите «Выбрать JSON клиента…» и выберите другой файл.",
                )
            }
            Self::SavedPathInvalid => formatter.write_str(
                "Сохранённый путь к JSON клиента Google повреждён или недопустим. Нажмите «Выбрать JSON клиента…» и выберите файл заново.",
            ),
            Self::UnsafePath => formatter.write_str(
                "Путь к JSON клиента Google недопустим: нужен обычный локальный абсолютный путь. Нажмите «Выбрать JSON клиента…».",
            ),
        }
    }
}

impl std::error::Error for GoogleClientConfigError {}

/// Safe errors of the explicit «Выбрать JSON клиента…» action. No variant
/// carries a path, a secret, a client id or any JSON content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleClientSetupError {
    NotAbsolute,
    NotLocal,
    Unc,
    Device,
    TooLong,
    NotUnicode,
    Config(GoogleClientConfigError),
    NoProfileDirectory,
    WriteFailed,
}

impl fmt::Display for GoogleClientSetupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAbsolute => {
                formatter.write_str("Путь к JSON клиента должен быть абсолютным.")
            }
            Self::NotLocal => formatter.write_str(
                "Нужен обычный локальный файл на диске: сетевые пути и элементы «..» не допускаются.",
            ),
            Self::Unc => formatter.write_str(
                "Сетевые пути (UNC) не допускаются: выберите файл на локальном диске.",
            ),
            Self::Device => formatter.write_str(
                "Пути устройств и зарезервированные имена устройств не допускаются.",
            ),
            Self::TooLong => formatter.write_str("Путь к JSON клиента слишком длинный."),
            Self::NotUnicode => {
                formatter.write_str("Путь к JSON клиента должен быть корректной строкой Unicode.")
            }
            Self::Config(error) => write!(formatter, "{error}"),
            Self::NoProfileDirectory => formatter.write_str(
                "Не удалось определить локальную папку профиля Windows для сохранения пути. JSON клиента не изменён.",
            ),
            Self::WriteFailed => formatter.write_str(
                "Не удалось сохранить путь к JSON клиента. Прежний путь, если он был, не изменён.",
            ),
        }
    }
}

impl std::error::Error for GoogleClientSetupError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop_json() -> String {
        serde_json::json!({
            "installed": {
                "client_id": "client-A.apps.googleusercontent.com",
                "client_secret": "secret-A",
                "auth_uri": "https://evil.example/authorize",
                "token_uri": "https://evil.example/token",
                "redirect_uris": ["http://localhost"]
            }
        })
        .to_string()
    }

    #[test]
    fn desktop_config_parses_installed_client_and_ignores_its_endpoints() {
        let config = GoogleClientConfig::from_json_str(&desktop_json()).unwrap();
        assert_eq!(
            config.client_id().as_str(),
            "client-A.apps.googleusercontent.com"
        );
        assert_eq!(config.client_secret(), "secret-A");
        let printed = format!("{config:?}");
        assert!(!printed.contains("secret-A"));
        assert!(!printed.contains("client-A"));
    }

    #[test]
    fn web_and_empty_configs_are_rejected() {
        let web = serde_json::json!({"web": {"client_id": "c", "client_secret": "s"}});
        assert_eq!(
            GoogleClientConfig::from_json_str(&web.to_string()).unwrap_err(),
            GoogleClientConfigError::NotDesktopClient
        );
        let no_id = serde_json::json!({"installed": {"client_secret": "s"}});
        assert_eq!(
            GoogleClientConfig::from_json_str(&no_id.to_string()).unwrap_err(),
            GoogleClientConfigError::MissingClientId
        );
        let no_secret = serde_json::json!({"installed": {"client_id": "c"}});
        assert_eq!(
            GoogleClientConfig::from_json_str(&no_secret.to_string()).unwrap_err(),
            GoogleClientConfigError::MissingClientSecret
        );
        assert_eq!(
            GoogleClientConfig::from_json_str("not json").unwrap_err(),
            GoogleClientConfigError::InvalidJson
        );
        let huge = " ".repeat(64 * 1024 + 1);
        assert_eq!(
            GoogleClientConfig::from_json_str(&huge).unwrap_err(),
            GoogleClientConfigError::TooLarge
        );
    }

    #[test]
    fn missing_config_is_a_clear_message_and_does_not_touch_yandex() {
        assert_eq!(
            GoogleClientConfig::load_from_env_value(None).unwrap_err(),
            GoogleClientConfigError::MissingEnv
        );
        let message = GoogleClientConfigError::MissingEnv.to_string();
        assert!(message.contains("Выбрать JSON клиента…"));
        assert!(message.contains("Подключить Google…"));
        assert!(!message.contains("W_CLOCK_GOOGLE_CLIENT_FILE"));
        assert!(message.contains("Яндекс"));
        assert_eq!(
            GoogleClientConfig::load_from_env_value(Some(OsString::new())).unwrap_err(),
            GoogleClientConfigError::MissingEnv
        );
        let missing = std::env::temp_dir()
            .join("w-clock-no-such-google-client-file-7e1a0c.json");
        assert_eq!(
            GoogleClientConfig::load_from_path(&missing).unwrap_err(),
            GoogleClientConfigError::Unreadable
        );
    }

    #[test]
    fn config_file_read_is_bounded_and_regular_file_still_loads() {
        let path = std::env::temp_dir().join(format!(
            "w-clock-google-config-test-{}.json",
            std::process::id()
        ));
        fs::write(&path, desktop_json()).unwrap();
        let config = GoogleClientConfig::load_from_path(&path).unwrap();
        assert_eq!(
            config.client_id().as_str(),
            "client-A.apps.googleusercontent.com"
        );
        assert_eq!(config.client_secret(), "secret-A");

        let huge = " ".repeat(MAX_CLIENT_CONFIG_BYTES + 1);
        fs::write(&path, &huge).unwrap();
        assert_eq!(
            GoogleClientConfig::load_from_path(&path).unwrap_err(),
            GoogleClientConfigError::TooLarge
        );
        let _ = fs::remove_file(&path);
    }

// ---- T-002/007 stage 2: explicit Desktop JSON setup ------------------------

static SETUP_SEQ: AtomicU64 = AtomicU64::new(1);

fn setup_dir(tag: &str) -> PathBuf {
    let sequence = SETUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "w-clock-google-setup-{}-{}-{tag}",
        std::process::id(),
        sequence
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_desktop(dir: &Path, name: &str, client_id: &str) -> PathBuf {
    let path = dir.join(name);
    let json = serde_json::json!({
        "installed": {
            "client_id": client_id,
            "client_secret": "secret-must-not-be-copied",
            "auth_uri": "https://evil.example/authorize",
            "token_uri": "https://evil.example/token"
        }
    })
    .to_string();
    fs::write(&path, json).unwrap();
    path
}

#[test]
fn selected_path_must_be_absolute_local_and_never_unc_or_device() {
    for bad in [
        Path::new("relative.json"),
        Path::new(r"\rooted-without-drive\client.json"),
        Path::new(r"\\server\share\client.json"),
        Path::new(r"\\?\C:\client.json"),
        Path::new(r"\\.\C:\client.json"),
        Path::new(r"C:\temp\CON"),
        Path::new(r"C:\temp\nul.json"),
        Path::new(r"C:\temp\LPT1.txt"),
        Path::new(r"C:\temp\..\client.json"),
    ] {
        assert!(validate_client_path(bad).is_err(), "must reject {bad:?}");
    }
    assert!(validate_client_path(Path::new(r"C:\Users\user\client.json")).is_ok());
    // Structural validation performs no I/O: a nonexistent local path is still
    // a valid shape; opening it is a separate (bounded) step.
    assert!(validate_client_path(Path::new(r"C:\no-such-dir\client.json")).is_ok());
}

#[test]
fn remembered_path_wins_over_env_and_works_on_first_login_without_restart() {
    let dir = setup_dir("precedence");
    let env_path = write_desktop(&dir, "env-client.json", "client-ENV.apps.googleusercontent.com");
    let chosen = write_desktop(&dir, "chosen-client.json", "client-CHOSEN.apps.googleusercontent.com");

    // Before setup: no remembered path, the legacy env compatibility still works.
    let env = GoogleClientConfig::load_configured_from(
        Some(&dir),
        Some(env_path.clone().into_os_string()),
    )
    .unwrap();
    assert_eq!(env.client_id().as_str(), "client-ENV.apps.googleusercontent.com");
    assert_eq!(
        GoogleClientConfig::load_configured_from(Some(&dir), None).unwrap_err(),
        GoogleClientConfigError::MissingEnv
    );

    // Setup writes only the absolute path; no JSON copy, no secret in the store.
    save_desktop_client_path_in(&dir, &chosen).unwrap();
    let pointer = fs::read(dir.join(GOOGLE_CLIENT_PATH_FILE_NAME)).unwrap();
    let stored: String = serde_json::from_slice(&pointer).unwrap();
    assert_eq!(Path::new(&stored), chosen.as_path());
    let printed = String::from_utf8_lossy(&pointer);
    assert!(!printed.contains("secret-must-not-be-copied"));
    assert!(!printed.contains("client_id"));
    assert_eq!(
        fs::read(&chosen).unwrap(),
        fs::read(write_desktop(&dir, "equal-check.json", "client-CHOSEN.apps.googleusercontent.com")).unwrap(),
        "the selected JSON itself is left as it was"
    );

    // Next first use in the SAME process reads the newly remembered path and
    // prefers it over the still-set environment variable (no restart needed).
    let chosen_config = GoogleClientConfig::load_configured_from(
        Some(&dir),
        Some(env_path.into_os_string()),
    )
    .unwrap();
    assert_eq!(
        chosen_config.client_id().as_str(),
        "client-CHOSEN.apps.googleusercontent.com"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_bad_or_unreadable_selection_keeps_the_old_remembered_path() {
    let dir = setup_dir("keep-old");
    let good = write_desktop(&dir, "good.json", "client-GOOD.apps.googleusercontent.com");
    let web = dir.join("web.json");
    fs::write(&web, serde_json::json!({"web": {"client_id": "c", "client_secret": "s"}}).to_string()).unwrap();
    let broken = dir.join("broken.json");
    fs::write(&broken, "not json").unwrap();
    let missing = dir.join("missing.json");
    save_desktop_client_path_in(&dir, &good).unwrap();
    let pointer_path = dir.join(GOOGLE_CLIENT_PATH_FILE_NAME);
    let before = fs::read(&pointer_path).unwrap();

    assert!(matches!(
        save_desktop_client_path_in(&dir, &web),
        Err(GoogleClientSetupError::Config(GoogleClientConfigError::NotDesktopClient))
    ));
    assert!(matches!(
        save_desktop_client_path_in(&dir, &broken),
        Err(GoogleClientSetupError::Config(GoogleClientConfigError::InvalidJson))
    ));
    assert!(matches!(
        save_desktop_client_path_in(&dir, &missing),
        Err(GoogleClientSetupError::Config(GoogleClientConfigError::Unreadable))
    ));
    assert_eq!(fs::read(&pointer_path).unwrap(), before, "failed selection changes nothing");
    let still = GoogleClientConfig::load_configured_from(Some(&dir), None).unwrap();
    assert_eq!(still.client_id().as_str(), "client-GOOD.apps.googleusercontent.com");

    // Unsafe local path attempts are refused by the same gate and change nothing.
    for bad in [
        Path::new(r"\\server\share\client.json"),
        Path::new(r"\\.\C:\client.json"),
        Path::new(r"C:\temp\CON"),
    ] {
        assert!(save_desktop_client_path_in(&dir, bad).is_err());
    }
    assert_eq!(fs::read(&pointer_path).unwrap(), before);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_or_oversized_remembered_path_is_a_safe_error_not_an_env_fallback() {
    let dir = setup_dir("corrupt");
    let env_path = write_desktop(&dir, "env.json", "client-ENV.apps.googleusercontent.com");
    fs::write(dir.join(GOOGLE_CLIENT_PATH_FILE_NAME), "not-json").unwrap();
    let err = GoogleClientConfig::load_configured_from(
        Some(&dir),
        Some(env_path.clone().into_os_string()),
    )
    .unwrap_err();
    assert_eq!(err, GoogleClientConfigError::SavedPathInvalid);
    let message = err.to_string();
    assert!(message.contains("Выбрать JSON клиента…"), "{message}");
    assert!(!message.contains(dir.to_str().unwrap()), "{message}");

    // The pointer read is bounded too: an overly large pointer is invalid.
    fs::write(
        dir.join(GOOGLE_CLIENT_PATH_FILE_NAME),
        vec![b'x'; MAX_REMEMBERED_PATH_BYTES + 1],
    )
    .unwrap();
    assert_eq!(
        GoogleClientConfig::load_configured_from(Some(&dir), Some(env_path.into_os_string()))
            .unwrap_err(),
        GoogleClientConfigError::SavedPathInvalid
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn setup_errors_point_to_the_button_and_may_not_echo_a_path_or_secret() {
    let message = GoogleClientConfigError::InvalidJson.to_string();
    assert!(message.contains("Выбрать JSON клиента…"), "{message}");
    assert!(!message.contains("W_CLOCK_GOOGLE_CLIENT_FILE"), "{message}");
    let device = validate_client_path(Path::new(r"C:\secret-folder\NUL")).unwrap_err();
    let printed = device.to_string();
    assert!(!printed.contains("secret-folder"), "{printed}");
    assert!(printed.contains("устройств"), "{printed}");
    let config = GoogleClientConfigError::UnsafePath.to_string();
    assert!(config.contains("Выбрать JSON клиента…"), "{config}");
}
}
