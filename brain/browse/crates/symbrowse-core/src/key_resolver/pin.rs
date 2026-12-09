//! Operator pin that restricts state-key resolution to one provider.

use super::{ENV_KEY_NAME, KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE, ResolveError, VAULT_ENTRY_NAME};

pub const KEY_SOURCE_ENV_NAME: &str = "SYMBROWSE_KEY_SOURCE";

/// One provider selected with `SYMBROWSE_KEY_SOURCE`.
///
/// A pin is an explicit operator choice: it never falls back to another
/// provider, and an absent key in the pinned provider is an error instead of a
/// keyless (plaintext) store. Without a pin the default order is unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PinnedSource {
    Symvault,
    Keychain,
    Environment,
}

impl PinnedSource {
    /// Parse the raw variable; empty means no pin. The value is never echoed,
    /// because a mistyped pin could hold key material.
    pub fn parse(raw: &str) -> Result<Option<Self>, ResolveError> {
        match raw.trim() {
            "" => Ok(None),
            "symvault" => Ok(Some(Self::Symvault)),
            "keychain" => Ok(Some(Self::Keychain)),
            "env" => Ok(Some(Self::Environment)),
            _ => Err(ResolveError(format!(
                "{KEY_SOURCE_ENV_NAME}: unsupported value (expected symvault, keychain or env)"
            ))),
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Symvault => "symvault",
            Self::Keychain => "keychain",
            Self::Environment => "env",
        }
    }

    pub(super) fn absent_error(self) -> ResolveError {
        let detail = match self {
            Self::Symvault => format!("symvault entry {VAULT_ENTRY_NAME:?} is missing or empty"),
            Self::Keychain => {
                format!("keychain item {KEYCHAIN_SERVICE}/{KEYCHAIN_ACCOUNT} is missing or empty")
            }
            Self::Environment => format!("no key in the environment (set {ENV_KEY_NAME})"),
        };
        ResolveError(format!("{KEY_SOURCE_ENV_NAME}={}: {detail}", self.label()))
    }

    pub(super) fn unavailable_error(self) -> ResolveError {
        ResolveError(format!(
            "{KEY_SOURCE_ENV_NAME}={}: provider is unavailable for key provisioning",
            self.label()
        ))
    }
}
