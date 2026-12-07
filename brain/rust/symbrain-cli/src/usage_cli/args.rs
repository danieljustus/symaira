//! Parsing for `symbrain usage` and its `claim-reset` sub-usage.
//!
//! Everything here is credential-free: an invocation is classified before any
//! credential admission, process or read.
use std::ffi::OsString;

use symbrain_usage::ProviderSelection;

/// A Usage invocation classified before any credential admission or reads.
pub(crate) enum Invocation {
    Report {
        selection: ProviderSelection,
        all_accounts: bool,
    },
    Claim {
        provider: String,
        grant_id: String,
        confirm: bool,
    },
    ClaimHelp,
    ClaimUsage,
    SelectionError(String),
    MissingProviders,
    MissingAccounts,
    BadAccounts,
    Help,
    BadSyntax(Vec<u8>),
    UndefinedFlag(Vec<u8>),
    Unexpected(OsString),
}

pub(super) fn classify(args: &[OsString]) -> Invocation {
    let args = crate::normalize_flags(args);
    if let Some(first) = args.first()
        && first.as_encoded_bytes() == b"claim-reset"
    {
        return classify_claim(&args[1..]);
    }
    let selection = ProviderSelection::default();
    let mut selector = None;
    let mut all_accounts = false;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            return args.get(index + 1).map_or_else(
                || selected_invocation(selector, all_accounts, selection),
                |arg| Invocation::Unexpected(arg.clone()),
            );
        }
        if bytes.len() < 2 || !bytes.starts_with(b"-") {
            return Invocation::Unexpected(arg.clone());
        }
        let name = &bytes[if bytes[1] == b'-' { 2 } else { 1 }..];
        if name.is_empty() || matches!(name[0], b'-' | b'=') {
            return Invocation::BadSyntax(bytes.to_vec());
        }
        let mut parts = name.splitn(2, |byte| *byte == b'=');
        let name = parts.next().unwrap_or_default();
        if matches!(name, b"h" | b"help") {
            return Invocation::Help;
        }
        if name != b"providers" && name != b"accounts" {
            return Invocation::UndefinedFlag(name.to_vec());
        }
        let value = if let Some(value) = parts.next() {
            value
        } else {
            index += 1;
            let Some(value) = args.get(index) else {
                return if name == b"providers" {
                    Invocation::MissingProviders
                } else {
                    Invocation::MissingAccounts
                };
            };
            value.as_encoded_bytes()
        };
        if name == b"providers" {
            selector = Some(String::from_utf8_lossy(value).into_owned());
        } else {
            all_accounts = match value {
                b"all" => true,
                b"one" => false,
                _ => return Invocation::BadAccounts,
            };
        }
        index += 1;
    }
    // Match FlagSet: the final repeated flag wins, then validate all IDs.
    selected_invocation(selector, all_accounts, selection)
}

/// `claim-reset <provider> <grant-id> [--confirm]`: positionals in order, flags
/// anywhere. Nothing is resolved here.
fn classify_claim(args: &[OsString]) -> Invocation {
    let mut positionals: Vec<String> = Vec::new();
    let mut confirm = false;
    for arg in args {
        let bytes = arg.as_encoded_bytes();
        if bytes == b"--" {
            continue;
        }
        if bytes.len() > 1 && bytes.starts_with(b"-") {
            let name = &bytes[if bytes[1] == b'-' { 2 } else { 1 }..];
            match name {
                b"h" | b"help" => return Invocation::ClaimHelp,
                b"confirm" => confirm = true,
                _ => return Invocation::UndefinedFlag(name.to_vec()),
            }
            continue;
        }
        if positionals.len() == 2 {
            return Invocation::Unexpected(arg.clone());
        }
        positionals.push(String::from_utf8_lossy(bytes).into_owned());
    }
    if positionals.len() != 2 {
        return Invocation::ClaimUsage;
    }
    let grant_id = positionals.pop().unwrap_or_default();
    let provider = positionals.pop().unwrap_or_default();
    Invocation::Claim {
        provider,
        grant_id,
        confirm,
    }
}

fn selected_invocation(
    selector: Option<String>,
    all_accounts: bool,
    default: ProviderSelection,
) -> Invocation {
    let selection = match selector {
        None => default,
        Some(value) => match ProviderSelection::parse(&value) {
            Ok(selection) => selection,
            Err(error) => return Invocation::SelectionError(error),
        },
    };
    Invocation::Report {
        selection,
        all_accounts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn claim_reset_parses_positionals_and_flags() {
        match classify(&args(&["claim-reset", "claude", "g1"])) {
            Invocation::Claim {
                provider,
                grant_id,
                confirm,
            } => {
                assert_eq!(provider, "claude");
                assert_eq!(grant_id, "g1");
                assert!(!confirm);
            }
            _ => panic!("expected a claim invocation"),
        }
        assert!(matches!(
            classify(&args(&["claim-reset", "claude", "g1", "--confirm"])),
            Invocation::Claim { confirm: true, .. }
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "claude", "--confirm", "g1"])),
            Invocation::Claim { confirm: true, .. }
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "--help"])),
            Invocation::ClaimHelp
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "claude"])),
            Invocation::ClaimUsage
        ));
        assert!(matches!(
            classify(&args(&["claim-reset", "claude", "g1", "extra"])),
            Invocation::Unexpected(_)
        ));
        match classify(&args(&["claim-reset", "claude", "g1", "--bogus"])) {
            Invocation::UndefinedFlag(name) => assert_eq!(name, b"bogus"),
            _ => panic!("expected an undefined flag"),
        }
    }

    #[test]
    fn accounts_accepts_one_and_all_and_rejects_the_rest() {
        assert!(matches!(
            classify(&args(&["--accounts", "all"])),
            Invocation::Report {
                all_accounts: true,
                ..
            }
        ));
        assert!(matches!(
            classify(&args(&["--accounts=one"])),
            Invocation::Report {
                all_accounts: false,
                ..
            }
        ));
        assert!(matches!(
            classify(&args(&["--accounts"])),
            Invocation::MissingAccounts
        ));
        assert!(matches!(
            classify(&args(&["--accounts", "many"])),
            Invocation::BadAccounts
        ));
        assert!(matches!(
            classify(&args(&["--accounts", "all", "--providers", "codex"])),
            Invocation::Report {
                all_accounts: true,
                ..
            }
        ));
    }
}
