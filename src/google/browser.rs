//! Opening the Google authorization page in the system browser.
//!
//! The production launcher calls `ShellExecuteW` with `lpParameters == NULL`,
//! so there is no command line and no shell interpreter. It never opens a
//! browser at module load or during configuration parsing: only an explicit
//! OAuth login command calls `open` with the fixed authorization endpoint.

use std::fmt;

use url::Url;

const MAX_BROWSER_URL_BYTES: usize = 4096;
const AUTHORIZATION_PATH: &str = "/o/oauth2/v2/auth";

/// Browser launcher seam used by tests and by the production window command.
pub trait GoogleBrowser: Send + Sync {
    fn open(&self, url: &str) -> Result<(), GoogleBrowserError>;
}

/// Browser failure without the URL or any OAuth value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleBrowserError {
    InvalidUrl,
    LaunchFailed,
    Unsupported,
}

impl fmt::Display for GoogleBrowserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidUrl => "refusing to open a URL that is not the Google authorization endpoint",
            Self::LaunchFailed => "the system browser could not be launched",
            Self::Unsupported => "the system browser is available only on Windows",
        })
    }
}

impl std::error::Error for GoogleBrowserError {}

/// Production launcher: the default system browser via `ShellExecuteW`.
pub struct SystemBrowser;

impl GoogleBrowser for SystemBrowser {
    fn open(&self, url: &str) -> Result<(), GoogleBrowserError> {
        validate_auth_url(url)?;
        platform::open(url)
    }
}

/// Only the fixed Google authorization endpoint can ever reach a browser.
pub(super) fn validate_auth_url(url: &str) -> Result<(), GoogleBrowserError> {
    if url.len() > MAX_BROWSER_URL_BYTES
        || url.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return Err(GoogleBrowserError::InvalidUrl);
    }
    let parsed = Url::parse(url).map_err(|_| GoogleBrowserError::InvalidUrl)?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("accounts.google.com")
        || parsed.path() != AUTHORIZATION_PATH
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.fragment().is_some()
    {
        return Err(GoogleBrowserError::InvalidUrl);
    }
    Ok(())
}

#[cfg(windows)]
mod platform {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use super::GoogleBrowserError;

    pub(super) fn open(url: &str) -> Result<(), GoogleBrowserError> {
        let operation: Vec<u16> = std::ffi::OsStr::new("open")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let file: Vec<u16> = std::ffi::OsStr::new(url)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // lpParameters and lpDirectory are NULL: the URL is not a command line.
        let result = unsafe {
            ShellExecuteW(
                null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        };
        if (result as isize) > 32 {
            Ok(())
        } else {
            Err(GoogleBrowserError::LaunchFailed)
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::GoogleBrowserError;

    pub(super) fn open(_url: &str) -> Result<(), GoogleBrowserError> {
        Err(GoogleBrowserError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_fixed_google_authorization_https_endpoint_is_accepted() {
        assert!(validate_auth_url(
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=a&state=b"
        )
        .is_ok());
        for url in [
            "http://accounts.google.com/o/oauth2/v2/auth",
            "https://accounts.google.com.evil.example/o/oauth2/v2/auth",
            "https://evil.example/o/oauth2/v2/auth?next=https://accounts.google.com/o/oauth2/v2/auth",
            "https://accounts.google.com/other",
            "javascript:alert(1)",
            "https://accounts.google.com/o/oauth2/v2/auth?x=a\r\nb",
        ] {
            assert_eq!(validate_auth_url(url), Err(GoogleBrowserError::InvalidUrl), "{url}");
        }
        let too_long = format!(
            "https://accounts.google.com/o/oauth2/v2/auth?x={}",
            "a".repeat(5000)
        );
        assert_eq!(validate_auth_url(&too_long), Err(GoogleBrowserError::InvalidUrl));
    }
}
