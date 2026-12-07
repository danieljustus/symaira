//! Structured `Retry-After` on the report (#1432): a machine field next to the
//! unchanged message, emitted only when the caller asks for it.
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::{FixtureTransport, Provider, Response, Service, UsageError};

fn rate_limited(status: u16, retry_after: Option<&str>) -> Response {
    let mut headers = BTreeMap::new();
    if let Some(value) = retry_after {
        headers.insert("Retry-After".to_owned(), value.to_owned());
    }
    Response {
        status,
        body: b"{\"error\":\"slow\"}".to_vec(),
        headers,
    }
}

fn service(response: Response) -> Service {
    let transport = FixtureTransport::new([("claude".to_owned(), response)].into());
    Service::with_transport(
        vec![Provider::fixture("claude", "Claude")],
        Arc::new(transport),
    )
}

#[test]
fn a_parsed_retry_after_is_a_machine_field_next_to_the_unchanged_message() {
    let report = service(rate_limited(429, Some("30")))
        .with_retry_after_field()
        .report();
    let row = &report.providers[0];
    assert_eq!(row.retry_after_seconds, Some(30));
    assert_eq!(
        row.error.as_deref(),
        Some(
            "all AI usage fallbacks failed: AI usage provider \"claude\" is rate limited; retry in 30s"
        )
    );
    let json = crate::report_json(&report).expect("serialize");
    assert!(
        json.contains(r#""retry_after_seconds":30"#),
        "machine field missing: {json}"
    );
}

#[test]
fn recorded_reports_stay_byte_identical_without_the_opt_in() {
    let report = service(rate_limited(429, Some("30"))).report();
    let row = &report.providers[0];
    assert_eq!(row.retry_after_seconds, None);
    let json = crate::report_json(&report).expect("serialize");
    assert!(!json.contains("retry_after_seconds"), "{json}");
}

#[test]
fn only_a_rate_limit_with_a_parseable_delta_carries_the_field() {
    for (response, expected) in [
        (rate_limited(500, Some("30")), None),
        (rate_limited(429, None), None),
        (rate_limited(429, Some("later")), None),
        (rate_limited(429, Some("-4")), None),
        (rate_limited(429, Some("0")), Some(0)),
        (rate_limited(429, Some("17.9")), Some(17)),
    ] {
        let report = service(response).with_retry_after_field().report();
        assert_eq!(report.providers[0].retry_after_seconds, expected);
    }
}

#[test]
fn a_chain_keeps_the_longest_requested_wait() {
    let status = |seconds: &str| UsageError::Status {
        provider: "claude".into(),
        status: 429,
        retry_after: Some(seconds.into()),
        detail: "rate limited".into(),
    };
    let chain = UsageError::chain("claude", vec![status("7"), status("17")]);
    assert_eq!(chain.retry_after_seconds(), Some(17));
    let mixed = UsageError::chain("claude", vec![status("7"), UsageError::exact("unreadable")]);
    assert_eq!(mixed.retry_after_seconds(), Some(7));
    assert_eq!(UsageError::exact("plain").retry_after_seconds(), None);
}
