// Multi-account discovery and per-login rows, opt-in only (#1434).
//
// The default report keeps one row per provider and names the login it read in
// the `accounts` list. `--accounts all` instead reports every local login of a
// provider as its own row: the login is read with its own credential, never
// merged with another login's usage, and identified by the same non-secret
// label the single-row report already uses. Credentials stay in memory and are
// never serialized, logged or echoed.

/// One discovered local login and the credential it was found with.
pub(crate) struct LocalLogin {
    pub(crate) label: String,
    pub(crate) source: String,
    pub(crate) token: String,
    pub(crate) expires_at: Option<SystemTime>,
    pub(crate) plan: Option<String>,
}

fn remember(
    logins: &mut Vec<LocalLogin>,
    tokens: &mut Vec<String>,
    login: LocalLogin,
) {
    // The same login can be reachable twice (the CLI file and the keychain item
    // that mirrors it). Report it once, and never merge two logins into a row.
    if login.token.is_empty()
        || tokens.iter().any(|token| token == &login.token)
        || logins.iter().any(|existing| existing.label == login.label)
    {
        return;
    }
    tokens.push(login.token.clone());
    logins.push(login);
}

fn default_label(default_id: Option<&str>) -> String {
    default_id.map_or_else(
        || "unattributed".to_owned(),
        |id| crate::accounts::label("claude", id),
    )
}

/// Every Claude login on this machine, default login first, then the keychain
/// items in stable service order. On other platforms only the CLI file logins
/// are discovered; the keychain is macOS-only.
pub(crate) fn claude_local_logins() -> Vec<LocalLogin> {
    let home = home();
    let default_id = claude_cli_account_id(&home);
    let mut logins = Vec::new();
    let mut tokens: Vec<String> = Vec::new();
    if let Some(contents) = read_provider_credentials(&home.join(".claude/.credentials.json")) {
        let plan = claude_plan_from_credentials(&contents);
        if let Some(accounts) = claude_accounts(&contents) {
            for (key, token) in accounts {
                // Go prefers a nonempty `default` entry; every other entry names
                // its own account, whose label is the same hash the report uses.
                let label = if key == "default" {
                    default_label(default_id.as_deref())
                } else {
                    crate::accounts::label("claude", &key)
                };
                remember(
                    &mut logins,
                    &mut tokens,
                    LocalLogin {
                        label,
                        source: "file".into(),
                        token,
                        expires_at: None,
                        plan: plan.clone(),
                    },
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut services = claude_keychain_service_names();
        if services.is_empty() {
            // The listing only names suffixed items; the bare item is still
            // worth one attempt, exactly as the single-row reader does.
            services.push(CLAUDE_KEYCHAIN_SERVICE.to_owned());
        }
        for service in services {
            let Some((token, expires_at)) = claude_keychain_service_credential(&service) else {
                continue;
            };
            let plan = take_claude_keychain_plan();
            let label = if service == CLAUDE_KEYCHAIN_SERVICE {
                default_label(default_id.as_deref())
            } else {
                service
                    .strip_prefix(&format!("{CLAUDE_KEYCHAIN_SERVICE}-"))
                    .map_or_else(|| "unattributed".to_owned(), |suffix| {
                        format!("claude-keychain-{suffix}")
                    })
            };
            remember(
                &mut logins,
                &mut tokens,
                LocalLogin {
                    label,
                    source: "keychain".into(),
                    token,
                    expires_at,
                    plan,
                },
            );
        }
    }
    logins
}

/// One configured provider per discovered login, in discovery order.
pub(crate) fn claude_providers_from_logins(logins: &[LocalLogin]) -> Vec<Provider> {
    logins
        .iter()
        .map(|login| {
            let mut provider = claude_from_resolved(
                None,
                None,
                Some((login.source.clone(), login.token.clone())),
                None,
                login.expires_at,
            );
            provider.plan.clone_from(&login.plan);
            provider.account_label = Some(login.label.clone());
            provider.accounts = vec![crate::AccountRef {
                label: login.label.clone(),
                source: login.source.clone(),
                state: "used".into(),
                detail: None,
            }];
            provider
        })
        .collect()
}

/// The OAuth login `claim-reset` may spend a grant of: exactly the login the
/// single-row report reads, named with the same non-secret label (#1431).
pub(crate) fn claude_claim_login() -> Option<crate::reset_claim::ClaimLogin> {
    let provider = claude();
    let token = provider
        .credentials
        .iter()
        .find(|(source, _)| source == "oauth")
        .map(|(_, token)| token.clone())?;
    let label = provider
        .accounts
        .iter()
        .find(|account| account.state == "used")
        .map(|account| account.label.clone())
        .or_else(|| {
            claude_cli_account_id(&home()).map(|id| crate::accounts::label("claude", &id))
        })
        .unwrap_or_else(|| "unattributed".to_owned());
    Some(crate::reset_claim::ClaimLogin { label, token })
}

/// Rows for `base` when the report should hold one row per local login.
///
/// Empty means "keep the single row": nothing extra was discovered, so the
/// default report is already complete. A credential that cannot be tied to a
/// local login (environment or vault reference) stays visible as its own
/// `unattributed` row instead of being dropped.
pub(crate) fn local_login_providers(base: &Provider) -> Vec<Provider> {
    if base.id != "claude" {
        return Vec::new();
    }
    local_login_rows(base, &claude_local_logins())
}

/// The pure part of [`local_login_providers`]: the rows for a known login set.
pub(crate) fn local_login_rows(base: &Provider, logins: &[LocalLogin]) -> Vec<Provider> {
    let variants = claude_providers_from_logins(logins);
    if variants.is_empty() {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let base_is_local = matches!(
        base.auth_status.source.as_deref(),
        Some("file" | "keychain")
    );
    if base.configured && !base_is_local {
        let mut unattributed = base.clone();
        unattributed.account_label = Some("unattributed".into());
        unattributed.accounts = Vec::new();
        rows.push(unattributed);
    }
    rows.extend(variants);
    rows
}
