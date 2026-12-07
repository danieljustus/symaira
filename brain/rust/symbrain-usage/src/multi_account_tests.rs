//! All-accounts rows (#1434): one row per local login, built from an injected
//! login list. No test reads the real keychain or the real home directory.
use super::{LocalLogin, claude_from_resolved, local_login_providers, local_login_rows};
use crate::{Provider, Request, Response, Service, Transport};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

fn login(label: &str, token: &str, plan: Option<&str>) -> LocalLogin {
    LocalLogin {
        label: label.to_owned(),
        source: "keychain".to_owned(),
        token: token.to_owned(),
        expires_at: None,
        plan: plan.map(str::to_owned),
    }
}

/// Answers each request with a meter derived from the bearer token, so two rows
/// only see their own snapshot.
#[derive(Default)]
struct PerLoginTransport {
    seen: Mutex<Vec<String>>,
}

impl Transport for PerLoginTransport {
    fn request(&self, request: Request) -> Result<Response, String> {
        let token = request
            .headers
            .get("Authorization")
            .cloned()
            .unwrap_or_default();
        let used = if token.ends_with("aaa") { 11 } else { 22 };
        self.seen.lock().expect("seen").push(token);
        Ok(Response {
            status: 200,
            body: format!(r#"{{"five_hour":{{"limit":100,"utilized":{used}}}}}"#).into_bytes(),
            headers: BTreeMap::new(),
        })
    }
}

fn local_base() -> Provider {
    claude_from_resolved(
        None,
        None,
        Some(("file".to_owned(), "file-token".to_owned())),
        None,
        None,
    )
}

fn base_without_account_id() -> Provider {
    claude_from_resolved(
        None,
        None,
        Some(("env".to_owned(), "env-token".to_owned())),
        None,
        None,
    )
}

#[test]
fn each_login_becomes_its_own_row_with_its_own_request() {
    let rows = local_login_rows(
        &local_base(),
        &[
            login("claude-aaaa", "token-aaa", Some("Max 5x")),
            login("claude-bbbb", "token-bbb", Some("Pro")),
        ],
    );
    assert_eq!(rows.len(), 2);
    let transport = Arc::new(PerLoginTransport::default());
    let report = Service::with_transport(rows, transport.clone()).report();
    assert_eq!(report.providers.len(), 2);
    assert_eq!(
        report.providers[0].account_label.as_deref(),
        Some("claude-aaaa")
    );
    assert_eq!(
        report.providers[1].account_label.as_deref(),
        Some("claude-bbbb")
    );
    assert_eq!(
        report.providers[0]
            .snapshot
            .as_ref()
            .expect("snapshot")
            .plan
            .as_deref(),
        Some("Max 5x")
    );
    assert_eq!(
        report.providers[0]
            .snapshot
            .as_ref()
            .expect("snapshot")
            .meters[0]
            .used
            .as_deref(),
        Some("11")
    );
    assert_eq!(
        report.providers[1]
            .snapshot
            .as_ref()
            .expect("snapshot")
            .meters[0]
            .used
            .as_deref(),
        Some("22")
    );
    let seen = transport.seen.lock().expect("seen").clone();
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&"Bearer token-aaa".to_owned()), "{seen:?}");
    assert!(seen.contains(&"Bearer token-bbb".to_owned()), "{seen:?}");
}

#[test]
fn the_all_accounts_json_names_labels_and_never_a_token() {
    let rows = local_login_rows(
        &local_base(),
        &[
            login("claude-aaaa", "token-aaa", None),
            login("claude-bbbb", "token-bbb", None),
        ],
    );
    let report = Service::with_transport(rows, Arc::new(PerLoginTransport::default())).report();
    let json = crate::report_json(&report).expect("serialize");
    assert!(json.contains(r#""account_label":"claude-aaaa""#), "{json}");
    assert!(json.contains(r#""account_label":"claude-bbbb""#), "{json}");
    assert!(json.contains(r#""state":"used""#), "{json}");
    assert!(!json.contains("token-aaa"), "{json}");
    assert!(!json.contains("token-bbb"), "{json}");
}

#[test]
fn the_default_single_row_never_gains_an_account_label() {
    let report =
        Service::with_transport(vec![local_base()], Arc::new(PerLoginTransport::default()))
            .report();
    assert_eq!(report.providers.len(), 1);
    let json = crate::report_json(&report).expect("serialize");
    assert!(!json.contains("account_label"), "{json}");
}

#[test]
fn a_credential_without_a_local_login_stays_as_an_unattributed_row() {
    let rows = local_login_rows(
        &base_without_account_id(),
        &[login("claude-aaaa", "token-aaa", None)],
    );
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].account_label.as_deref(), Some("unattributed"));
    assert_eq!(rows[0].auth_status.source.as_deref(), Some("env"));
    assert_eq!(rows[1].account_label.as_deref(), Some("claude-aaaa"));
}

#[test]
fn nothing_discovered_keeps_the_single_row() {
    assert!(local_login_rows(&local_base(), &[]).is_empty());
    // A provider without local-login discovery never expands, and the check
    // happens before any file or keychain read.
    assert!(local_login_providers(&crate::Provider::fixture("codex", "Codex")).is_empty());
}
