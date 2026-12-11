#![deny(unsafe_code)]

//! Signed-in precheck over a saved state or a live CDP cookie store (#1548).
//!
//! The verdict is derived from cookie *metadata* only: this module never
//! carries a cookie value into its result type, so no text, JSON or journal
//! entry produced from it can leak a secret. Callers pass the cookies they
//! already hold (a decoded state file or `Network.getCookies`); nothing here
//! navigates, fetches or touches the browser.

use serde::Serialize;

use crate::state::Cookie;

/// At least one unexpired cookie with a value exists for the origin.
pub const VERDICT_YES: &str = "yes";
/// Cookies exist for the origin, but every one of them is expired.
pub const VERDICT_NO: &str = "no";
/// Cookie metadata cannot answer the question (no cookies, or only empty ones).
pub const VERDICT_UNKNOWN: &str = "unknown";

/// Cookie-metadata verdict for one origin.
///
/// `count`, `valid`, `expired` and `session_only` describe the cookies that
/// match the origin. `earliest_expiry`/`earliest_cookie` name the first
/// expiring unexpired cookie. Cookie *names* are reported; values never are.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct OriginCheck {
    pub verdict: &'static str,
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub count: usize,
    pub valid: usize,
    pub expired: usize,
    pub session_only: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earliest_expiry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earliest_cookie: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub expired_cookies: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub session_cookies: Vec<String>,
}

impl OriginCheck {
    /// Process exit code contract: yes = 0, no = 1, unknown = 2.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self.verdict {
            VERDICT_YES => 0,
            VERDICT_NO => 1,
            _ => 2,
        }
    }

    #[must_use]
    pub fn signed_in(&self) -> bool {
        self.verdict == VERDICT_YES
    }
}

/// Reduces an origin argument to a bare lower-case host.
///
/// Accepts `app.example.com`, `app.example.com:8443`,
/// `https://app.example.com/login?x=1` and `//app.example.com`; rejects empty
/// input, whitespace and anything that still contains a path separator after
/// the URL parts were removed.
pub fn normalize_origin(raw: &str) -> Result<String, String> {
    let mut rest = raw.trim();
    if rest.is_empty() {
        return Err("origin is required".to_owned());
    }
    if rest.chars().any(char::is_whitespace) {
        return Err(format!("origin {raw:?} must not contain whitespace"));
    }
    if let Some(index) = rest.find("://") {
        rest = &rest[index + 3..];
    } else if let Some(stripped) = rest.strip_prefix("//") {
        rest = stripped;
    }
    if let Some(index) = rest.find(['/', '?', '#']) {
        rest = &rest[..index];
    }
    if let Some(index) = rest.rfind('@') {
        rest = &rest[index + 1..];
    }
    // Strip the port, keeping bracketed IPv6 literals intact.
    if rest.starts_with('[') {
        if let Some(end) = rest.find(']') {
            rest = &rest[..=end];
        }
    } else if let Some(index) = rest.find(':') {
        rest = &rest[..index];
    }
    let host = rest.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(format!("origin {raw:?} has no host"));
    }
    Ok(host)
}

/// Whether a CDP cookie `domain` (`.example.com` or `example.com`) covers
/// `host` (`app.example.com`). Boundary-safe: `example.com` never matches
/// `notexample.com`.
#[must_use]
pub fn domain_matches(cookie_domain: &str, host: &str) -> bool {
    let domain = cookie_domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() {
        return false;
    }
    domain == host || host.ends_with(&format!(".{domain}"))
}

fn is_session(cookie: &Cookie) -> bool {
    cookie.session || !cookie.expires.is_finite() || cookie.expires <= 0.0
}

fn expires_at(cookie: &Cookie) -> i64 {
    // Chrome reports session cookies with -1; clamp before the cast so a
    // malformed or absurd timestamp cannot wrap.
    cookie.expires.clamp(i64::MIN as f64, i64::MAX as f64) as i64
}

fn rfc3339(unix_seconds: i64) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp(unix_seconds)
        .ok()
        .and_then(|value| {
            value
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
}

/// Builds the verdict for `origin` from the cookies a caller already holds.
///
/// `now_unix` is the comparison instant in Unix seconds so callers and tests
/// agree on a single clock reading.
pub fn check(origin: &str, cookies: &[Cookie], now_unix: i64) -> Result<OriginCheck, String> {
    let host = normalize_origin(origin)?;
    let matching: Vec<&Cookie> = cookies
        .iter()
        .filter(|cookie| domain_matches(&cookie.domain, &host))
        .collect();
    let mut expired_cookies = Vec::new();
    let mut session_cookies = Vec::new();
    let mut valid = 0usize;
    let mut expired = 0usize;
    let mut session_only = 0usize;
    let mut earliest: Option<(i64, String)> = None;
    for cookie in &matching {
        if is_session(cookie) {
            session_only += 1;
            session_cookies.push(cookie.name.clone());
            if !cookie.value.is_empty() {
                // A session cookie is unexpired evidence until the browser closes.
                valid += 1;
            }
            continue;
        }
        if expires_at(cookie) <= now_unix {
            expired += 1;
            expired_cookies.push(cookie.name.clone());
            continue;
        }
        if !cookie.value.is_empty() {
            valid += 1;
        }
        let expiry = expires_at(cookie);
        match &earliest {
            Some((soonest, name))
                if (*soonest, name.as_str()) <= (expiry, cookie.name.as_str()) => {}
            _ => earliest = Some((expiry, cookie.name.clone())),
        }
    }
    expired_cookies.sort();
    expired_cookies.dedup();
    session_cookies.sort();
    session_cookies.dedup();
    let (earliest_expiry, earliest_cookie) = match earliest {
        Some((expiry, name)) => (rfc3339(expiry), Some(name)),
        None => (None, None),
    };
    let has_value = matching.iter().any(|cookie| !cookie.value.is_empty());
    let verdict = if matching.is_empty() || !has_value {
        VERDICT_UNKNOWN
    } else if valid > 0 {
        VERDICT_YES
    } else {
        VERDICT_NO
    };
    Ok(OriginCheck {
        verdict,
        origin: host,
        state: None,
        count: matching.len(),
        valid,
        expired,
        session_only,
        earliest_expiry,
        earliest_cookie,
        expired_cookies,
        session_cookies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, domain: &str, expires: f64, session: bool) -> Cookie {
        Cookie {
            name: name.to_owned(),
            value: "secret-value".to_owned(),
            domain: domain.to_owned(),
            path: "/".to_owned(),
            expires,
            size: 12,
            http_only: true,
            secure: true,
            session,
            same_site: String::new(),
        }
    }

    #[test]
    fn normalizes_every_accepted_origin_shape() {
        for raw in [
            "https://App.Example.com:8443/login?x=1",
            "app.example.com",
            "app.example.com:8443",
            "//app.example.com/path",
        ] {
            assert_eq!(normalize_origin(raw).unwrap(), "app.example.com", "{raw}");
        }
        assert!(normalize_origin("").is_err());
        assert!(normalize_origin("  ").is_err());
        assert!(normalize_origin("https://exa mple.com").is_err());
    }

    #[test]
    fn cookie_domains_are_boundary_safe() {
        assert!(domain_matches(".example.com", "app.example.com"));
        assert!(domain_matches("example.com", "example.com"));
        assert!(domain_matches("example.com", "app.example.com"));
        assert!(!domain_matches("example.com", "notexample.com"));
        assert!(!domain_matches("", "example.com"));
    }

    #[test]
    fn one_valid_and_one_expired_cookie_is_signed_in() {
        let now = 1_800_000_000;
        let cookies = [
            cookie("sid", ".example.com", (now + 3_600) as f64, false),
            cookie("stale", ".example.com", (now - 60) as f64, false),
        ];
        let check = check("app.example.com", &cookies, now).unwrap();
        assert_eq!(check.verdict, VERDICT_YES);
        assert_eq!(check.exit_code(), 0);
        assert_eq!((check.count, check.valid, check.expired), (2, 1, 1));
        assert_eq!(check.earliest_cookie.as_deref(), Some("sid"));
        assert_eq!(
            check.earliest_expiry.as_deref(),
            Some("2027-01-15T09:00:00Z"),
            "{check:?}"
        );
        assert_eq!(check.expired_cookies, vec!["stale".to_owned()]);
        assert!(check.session_cookies.is_empty());
    }

    #[test]
    fn only_expired_cookies_is_not_signed_in() {
        let now = 1_800_000_000;
        let cookies = [
            cookie("stale", ".example.com", (now - 60) as f64, false),
            cookie("older", "example.com", (now - 600) as f64, false),
        ];
        let check = check("https://app.example.com/x", &cookies, now).unwrap();
        assert_eq!(check.verdict, VERDICT_NO);
        assert_eq!(check.exit_code(), 1);
        assert!(check.earliest_expiry.is_none());
        assert_eq!(
            check.expired_cookies,
            vec!["older".to_owned(), "stale".to_owned()]
        );
    }

    #[test]
    fn session_cookies_are_reported_separately_and_count_as_evidence() {
        let now = 1_800_000_000;
        let cookies = [cookie("csrf", "app.example.com", -1.0, true)];
        let check = check("app.example.com", &cookies, now).unwrap();
        assert_eq!(check.verdict, VERDICT_YES);
        assert_eq!(check.session_only, 1);
        assert_eq!(check.session_cookies, vec!["csrf".to_owned()]);
        assert!(check.earliest_expiry.is_none());
    }

    #[test]
    fn a_foreign_origin_is_unknown() {
        let now = 1_800_000_000;
        let cookies = [cookie("sid", ".other.example", (now + 60) as f64, false)];
        let check = check("app.example.com", &cookies, now).unwrap();
        assert_eq!(check.verdict, VERDICT_UNKNOWN);
        assert_eq!(check.exit_code(), 2);
        assert_eq!(check.count, 0);
    }

    #[test]
    fn empty_values_are_not_evidence() {
        let now = 1_800_000_000;
        let mut cookie = cookie("empty", ".example.com", (now + 60) as f64, false);
        cookie.value.clear();
        let check = check("app.example.com", &[cookie], now).unwrap();
        assert_eq!(check.verdict, VERDICT_UNKNOWN);
    }

    #[test]
    fn the_report_never_contains_a_cookie_value() {
        let now = 1_800_000_000;
        let cookies = [cookie("sid", ".example.com", (now + 60) as f64, false)];
        let check = check("app.example.com", &cookies, now).unwrap();
        let rendered = serde_json::to_string(&check).unwrap();
        assert!(!rendered.contains("secret-value"), "{rendered}");
        assert!(rendered.contains("\"sid\""), "{rendered}");
    }
}
