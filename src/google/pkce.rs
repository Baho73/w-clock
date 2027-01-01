//! One-time OAuth state and PKCE (S256) values for the Desktop flow.
//!
//! Every value is generated from the operating system CSPRNG through
//! `ring::rand::SystemRandom`; nothing is derived from the clock or a counter.

use std::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};

const RANDOM_BYTES: usize = 32;
/// PKCE verifier length: base64url without padding of 32 random bytes (43 chars).
const VERIFIER_LEN: usize = 43;

/// One generated PKCE pair. No `Debug` printing of the verifier.
pub(super) struct Pkce {
    pub(super) verifier: String,
    pub(super) challenge: String,
}

impl fmt::Debug for Pkce {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Pkce")
            .field("verifier", &"<redacted>")
            .field("challenge_len", &self.challenge.len())
            .finish()
    }
}

impl Pkce {
    /// A fresh verifier and its `S256` challenge.
    pub(super) fn generate() -> Result<Self, PkceError> {
        let verifier = random_urlsafe(RANDOM_BYTES)?;
        debug_assert_eq!(verifier.len(), VERIFIER_LEN);
        let challenge = Self::challenge_for(&verifier);
        Ok(Self {
            verifier,
            challenge,
        })
    }

    /// RFC 7636: `BASE64URL-ENCODE(SHA256(ASCII(code_verifier)))` without padding.
    pub(super) fn challenge_for(verifier: &str) -> String {
        let digest = digest::digest(&digest::SHA256, verifier.as_bytes());
        URL_SAFE_NO_PAD.encode(digest.as_ref())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PkceError {
    RandomSourceUnavailable,
}

/// A URL-safe random token (state or PKCE verifier) of `byte_count` bytes.
pub(super) fn random_urlsafe(byte_count: usize) -> Result<String, PkceError> {
    let mut bytes = vec![0u8; byte_count];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| PkceError::RandomSourceUnavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_the_rfc7636_appendix_b_vector() {
        // RFC 7636, Appendix B.
        assert_eq!(
            Pkce::challenge_for("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn state_and_verifier_are_fresh_url_safe_random_values() {
        let first = Pkce::generate().unwrap();
        let second = Pkce::generate().unwrap();
        let state_a = random_urlsafe(RANDOM_BYTES).unwrap();
        let state_b = random_urlsafe(RANDOM_BYTES).unwrap();
        assert_eq!(first.verifier.len(), VERIFIER_LEN);
        assert!((43..=128).contains(&first.verifier.len()));
        assert_eq!(first.challenge.len(), 43);
        assert_eq!(state_a.len(), 43);
        assert_ne!(first.verifier, second.verifier);
        assert_ne!(first.challenge, second.challenge);
        assert_ne!(state_a, state_b);
        for value in [&first.verifier, &first.challenge, &state_a] {
            assert!(value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
        }
        assert_eq!(first.challenge, Pkce::challenge_for(&first.verifier));
    }
}
