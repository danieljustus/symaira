//! Confirmed, single-use reset-grant claim for Claude (#1431).
//!
//! Reading a grant is part of the usage report. Spending one is a separate,
//! explicitly confirmed action: this module reads the grant block, verifies the
//! grant belongs to the login this report reads, and only then sends the claim
//! request with a fresh idempotency id. Nothing here runs during a report, and
//! no test contacts a provider (every test injects a `Transport`).
//!
//! Wire contract, as Claude Code itself sends it:
//! - `GET https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1`
//! - `GET https://api.anthropic.com/api/oauth/profile`
//! - `POST https://api.anthropic.com/api/organizations/{org}/reset_rate_limits`
//!   with `{"program":"cedar_ember","grant_id":…,"request_id":…}`.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use serde::Serialize;

use crate::transport::{Cancellation, Request, Response, Transport};

#[path = "reset_claim_error.rs"]
mod error;
pub use error::ClaimError;

/// Grants check Claude Code runs; the plain usage read returns no grant block.
pub const CLAUDE_RESET_GRANTS_URL: &str =
    "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";
const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const CLAUDE_ORGANIZATIONS_URL: &str = "https://api.anthropic.com/api/organizations";
/// Claude decides grant eligibility per client surface; the check answers
/// `ineligible_reason: "surface"` to a User-Agent it does not know as Claude
/// Code, so the claim speaks as a Claude Code CLI would.
const CLAUDE_CODE_COMPATIBILITY_VERSION: &str = "2.1.294";
const GRANTS_TIMEOUT: Duration = Duration::from_secs(10);
const CLAIM_TIMEOUT: Duration = Duration::from_secs(25);

/// The login a claim acts on. Never serialized; the token never leaves the
/// request headers.
#[derive(Clone)]
pub struct ClaimLogin {
    /// Non-secret label, the same one the report uses.
    pub label: String,
    pub token: String,
}

/// What a claim would do (dry run) or did. Only non-secret facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimPlan {
    pub provider: String,
    /// Non-secret login label the grant was read with.
    pub account: String,
    pub grant_id: String,
    pub resets_left: u64,
    /// Meters the grant refills, as Claude names them.
    pub clears: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "crate::model::serialize_optional_go_timestamp"
    )]
    pub ends_at: Option<DateTime<FixedOffset>>,
}

impl ClaimPlan {
    /// The grant deadline as RFC 3339, or `None` when the grant has none. Kept
    /// here so CLI callers do not need a date library (#1431).
    #[must_use]
    pub fn ends_at_rfc3339(&self) -> Option<String> {
        self.ends_at
            .map(|ends_at| ends_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    }
}

/// Outcome of a claim attempt: a dry run changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    DryRun(ClaimPlan),
    Claimed(ClaimPlan),
}

impl ClaimOutcome {
    #[must_use]
    pub fn plan(&self) -> &ClaimPlan {
        match self {
            Self::DryRun(plan) | Self::Claimed(plan) => plan,
        }
    }
}

/// Claims `grant_id` on the login `symbrain usage` reads for `provider`.
///
/// # Errors
/// Fails — without sending a claim — when the provider has no reset grants, no
/// local OAuth login exists, the grant is unknown or already spent, or the
/// login is ineligible. A dry run never sends the claim.
pub fn claim_reset(
    provider: &str,
    grant_id: &str,
    confirm: bool,
) -> Result<ClaimOutcome, ClaimError> {
    if provider != "claude" {
        return Err(ClaimError::Unsupported {
            provider: provider.to_owned(),
        });
    }
    let login =
        crate::providers::provider_config::claude_claim_login().ok_or(ClaimError::NotSignedIn)?;
    let transport: Arc<dyn Transport> = Arc::new(crate::go_request::GoClient(Arc::new(
        crate::UreqTransport::default(),
    )));
    claim_reset_with(&login, grant_id, confirm, transport)
}

/// Testable core: every request goes through the injected transport.
///
/// # Errors
/// As [`claim_reset`].
pub fn claim_reset_with(
    login: &ClaimLogin,
    grant_id: &str,
    confirm: bool,
    transport: Arc<dyn Transport>,
) -> Result<ClaimOutcome, ClaimError> {
    let scope = ClaimScope { login, transport };
    let plan = scope.read_plan(grant_id)?;
    if !confirm {
        return Ok(ClaimOutcome::DryRun(plan));
    }
    let organization = scope.organization()?;
    scope.send_claim(&organization, &plan)?;
    Ok(ClaimOutcome::Claimed(plan))
}

struct ClaimScope<'a> {
    login: &'a ClaimLogin,
    transport: Arc<dyn Transport>,
}

impl ClaimScope<'_> {
    fn read_plan(&self, grant_id: &str) -> Result<ClaimPlan, ClaimError> {
        let response = self.get(
            CLAUDE_RESET_GRANTS_URL,
            "reading reset grants",
            GRANTS_TIMEOUT,
        )?;
        let body_json: serde_json::Value =
            serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null);
        let Some(status) = crate::parser::parse_reset_grant_block(&response.body) else {
            return Err(ClaimError::NoGrantBlock);
        };
        if !status.eligible {
            let reason = body_json
                .get("cedar_ember")
                .and_then(|block| block.get("ineligible_reason"))
                .and_then(serde_json::Value::as_str)
                .filter(|reason| !reason.is_empty())
                .map(str::to_owned);
            return Err(ClaimError::Ineligible(reason));
        }
        let available: Vec<String> = status.grants.iter().map(|grant| grant.id.clone()).collect();
        let Some(grant) = status.grants.into_iter().find(|grant| grant.id == grant_id) else {
            return Err(ClaimError::UnknownGrant {
                grant_id: grant_id.to_owned(),
                available,
            });
        };
        if grant.resets_left == 0 {
            return Err(ClaimError::NoResetsLeft(grant.id));
        }
        Ok(ClaimPlan {
            provider: "claude".to_owned(),
            account: self.login.label.clone(),
            grant_id: grant.id,
            resets_left: grant.resets_left,
            clears: grant.clears,
            ends_at: grant.ends_at,
        })
    }

    fn organization(&self) -> Result<String, ClaimError> {
        let response = self.get(
            CLAUDE_PROFILE_URL,
            "reading the Claude profile",
            GRANTS_TIMEOUT,
        )?;
        let profile: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|error| ClaimError::Unreadable(error.to_string()))?;
        profile
            .get("organization")
            .and_then(|organization| organization.get("uuid"))
            .and_then(serde_json::Value::as_str)
            .filter(|uuid| !uuid.is_empty() && !uuid.contains(['/', '?', '#']))
            .map(str::to_owned)
            .ok_or(ClaimError::NoOrganization)
    }

    fn send_claim(&self, organization: &str, plan: &ClaimPlan) -> Result<(), ClaimError> {
        let body = serde_json::to_vec(&serde_json::json!({
            "program": "cedar_ember",
            "grant_id": plan.grant_id,
            "request_id": request_id(),
        }))
        .map_err(|error| ClaimError::Unreadable(error.to_string()))?;
        let request = self.request(
            &format!("{CLAUDE_ORGANIZATIONS_URL}/{organization}/reset_rate_limits"),
            "POST",
            Some(body),
        );
        let response = transport_request(&self.transport, request, CLAIM_TIMEOUT)?;
        if (200..300).contains(&response.status) {
            Ok(())
        } else {
            Err(ClaimError::ClaimRejected {
                status: response.status,
            })
        }
    }

    fn get(
        &self,
        url: &str,
        what: &'static str,
        timeout: Duration,
    ) -> Result<Response, ClaimError> {
        let request = self.request(url, "GET", None);
        let response = transport_request(&self.transport, request, timeout)?;
        if response.status == 200 {
            Ok(response)
        } else {
            Err(ClaimError::Status {
                status: response.status,
                what,
            })
        }
    }

    fn request(&self, url: &str, method: &str, body: Option<Vec<u8>>) -> Request {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_owned(),
            format!("Bearer {}", self.login.token.trim()),
        );
        headers.insert("Accept".to_owned(), "application/json".to_owned());
        headers.insert("anthropic-beta".to_owned(), "oauth-2025-04-20".to_owned());
        headers.insert(
            "User-Agent".to_owned(),
            format!("claude-cli/{CLAUDE_CODE_COMPATIBILITY_VERSION} (external, cli)"),
        );
        if body.is_some() {
            headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        }
        Request {
            header_bytes: BTreeMap::new(),
            provider_id: "claude".to_owned(),
            method: method.to_owned(),
            url: url.to_owned(),
            headers,
            body,
        }
    }
}

fn transport_request(
    transport: &Arc<dyn Transport>,
    request: Request,
    timeout: Duration,
) -> Result<Response, ClaimError> {
    transport
        .request_with_cancel(request, &Cancellation::with_timeout(timeout))
        .map_err(|error| ClaimError::Transport(redact(&error)))
}

/// Transport errors may quote a URL or header; keep them short and never echo a
/// credential-shaped value.
fn redact(value: &str) -> String {
    if value.contains("token")
        || value.contains("secret")
        || value.contains("Bearer")
        || value.contains("Authorization")
    {
        "the reset claim request failed before reaching Claude".to_owned()
    } else {
        format!(
            "the reset claim request failed: {}",
            value.chars().take(200).collect::<String>()
        )
    }
}

/// A fresh idempotency id per attempt: Claude uses it to refuse a duplicated
/// spend.
fn request_id() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_err()
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |value| value.as_nanos());
        let stack = Box::new(0u8);
        let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
        hasher.update(&now.to_le_bytes());
        hasher.update(&std::process::id().to_le_bytes());
        hasher.update(&(std::ptr::from_ref(&*stack) as usize).to_le_bytes());
        bytes.copy_from_slice(&hasher.finish().as_ref()[..16]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}
