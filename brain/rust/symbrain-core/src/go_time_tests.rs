//! Format and parse parity for [`go_time`], against the spellings the sealed
//! Go records contain.

use super::*;
use time::macros::datetime;

fn at(nanos: u32) -> OffsetDateTime {
    datetime!(2026-09-18 13:19:17 UTC)
        .replace_nanosecond(nanos)
        .unwrap()
}

#[test]
fn rfc3339_precision_is_fixed_width_or_shortest() {
    assert_eq!(rfc3339_secs(at(0)), "2026-09-18T13:19:17Z");
    assert_eq!(rfc3339_secs(at(123_456_789)), "2026-09-18T13:19:17Z");
    assert_eq!(rfc3339_millis(at(0)), "2026-09-18T13:19:17.000Z");
    assert_eq!(rfc3339_millis(at(123_456_789)), "2026-09-18T13:19:17.123Z");
    assert_eq!(rfc3339_micros(at(1_000)), "2026-09-18T13:19:17.000001Z");
    assert_eq!(rfc3339_nanos(at(1)), "2026-09-18T13:19:17.000000001Z");
    assert_eq!(
        rfc3339_nanos(at(120_000_000)),
        "2026-09-18T13:19:17.120000000Z"
    );
    assert_eq!(rfc3339_auto(at(0)), "2026-09-18T13:19:17Z");
    assert_eq!(rfc3339_auto(at(120_000_000)), "2026-09-18T13:19:17.120Z");
    assert_eq!(rfc3339_auto(at(1_000)), "2026-09-18T13:19:17.000001Z");
    assert_eq!(rfc3339_auto(at(1)), "2026-09-18T13:19:17.000000001Z");
    assert_eq!(rfc3339_plain(at(1)), "2026-09-18T13:19:17.000000001+00:00");
    assert_eq!(rfc3339_plain(at(0)), "2026-09-18T13:19:17+00:00");
}

#[test]
fn rfc3339_nano_trims_trailing_zeros_like_go() {
    assert_eq!(go_rfc3339_nano(at(0)), "2026-09-18T13:19:17Z");
    assert_eq!(
        go_rfc3339_nano(at(716_839_300)),
        "2026-09-18T13:19:17.7168393Z"
    );
    assert_eq!(go_rfc3339_nano(at(500_000_000)), "2026-09-18T13:19:17.5Z");
}

#[test]
fn non_utc_offsets_keep_their_spelling() {
    let zoned = datetime!(2026-09-18 13:19:17 +02:30);
    assert_eq!(rfc3339_secs(zoned), "2026-09-18T13:19:17+02:30");
    assert_eq!(
        rfc3339_secs(zoned.to_offset(UtcOffset::UTC)),
        "2026-09-18T10:49:17Z"
    );
    assert_eq!(rfc3339_plain(zoned), "2026-09-18T13:19:17+02:30");
    let west = datetime!(2026-09-18 13:19:17 -07:00);
    assert_eq!(rfc3339_secs(west), "2026-09-18T13:19:17-07:00");
}

#[test]
fn parsing_accepts_the_lenient_rfc3339_spellings() {
    let expected = at(0);
    for text in [
        "2026-09-18T13:19:17Z",
        "2026-09-18t13:19:17z",
        "2026-09-18 13:19:17Z",
        "2026-09-18T13:19:17+00:00",
        "2026-09-18T15:19:17+02:00",
        "2026-09-18T13:19:17.000Z",
        "2026-09-18T13:19:17.000000000Z",
    ] {
        let parsed = parse_rfc3339(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        assert_eq!(parsed, expected, "{text}");
    }
    assert_eq!(
        parse_rfc3339("2026-09-18T13:19:17.123456789123Z").unwrap(),
        at(123_456_789)
    );
    assert!(parse_rfc3339("2026-09-18T13:19:17,5Z").is_err());
}

#[test]
fn parsing_rejects_malformed_timestamps() {
    for text in [
        "2026-09-18T13:19:17",
        "2026-09-18T13:19:17.Z",
        "2026-09-18T13:19:17+0100",
        "2026-09-18T13:19:17+24:00",
        "2026-09-18T24:00:00Z",
        "2026-02-30T00:00:00Z",
        "2026-09-18T13:19:17Z ",
        "2026-09-18T13:19:17ZZ",
        " 2026-09-18T13:19:17Z",
        "not a timestamp",
        "",
    ] {
        assert!(parse_rfc3339(text).is_err(), "accepted {text:?}");
    }
}

#[test]
fn flexible_parsing_accepts_the_str_parse_spellings() {
    assert_eq!(parse_flexible("2026-09-18T13:19:17+0000").unwrap(), at(0));
    assert_eq!(parse_flexible(" 2026-09-18T13:19:17Z ").unwrap(), at(0));
    assert_eq!(
        parse_flexible("2026-09-18T13:19:17.5z").unwrap(),
        at(500_000_000)
    );
    assert_eq!(parse_flexible("2026-09-18 13:19:17Z").unwrap(), at(0));
    assert!(parse_flexible("2026-09-18T13:19:17").is_err());
}

#[test]
fn strftime_matches_the_recorded_layouts() {
    let value = at(0);
    assert_eq!(
        format_strftime(value, "%Y-%m-%dT%H:%M:%SZ"),
        "2026-09-18T13:19:17Z"
    );
    assert_eq!(
        format_strftime(value, "%Y-%m-%d %H:%M:%S"),
        "2026-09-18 13:19:17"
    );
    assert_eq!(format_strftime(value, "%Y%m%dT%H%M%SZ"), "20260918T131917Z");
    assert_eq!(
        format_strftime(value, "%Y/%m/%d %H:%M:%S"),
        "2026/09/18 13:19:17"
    );
    assert_eq!(format_strftime(value, "%Y-%m-%d"), "2026-09-18");
    assert_eq!(format_strftime(value, "%Y-%m-%d %H:%M"), "2026-09-18 13:19");
    assert_eq!(
        format_strftime(value, "-%m-%dT%H:%M:%S%.9fZ"),
        "-09-18T13:19:17.000000000Z"
    );
    assert_eq!(format_strftime(value, "%z"), "+0000");
    assert_eq!(format_strftime(value, "%:z"), "+00:00");
    assert_eq!(format_strftime(value, "100%%"), "100%");
}

#[test]
fn strftime_parsing_reads_the_recorded_layouts() {
    let date_only = parse_strftime("2026-09-18", "%Y-%m-%d").unwrap();
    assert_eq!(date_only, datetime!(2026-09-18 00:00:00));
    assert_eq!(parse_strftime("2026-9-18", "%Y-%m-%d").unwrap(), date_only);
    assert!(parse_strftime("2026-09-18x", "%Y-%m-%d").is_none());
    assert_eq!(
        parse_strftime("2026-09-18T13-02-03", "%Y-%m-%dT%H-%M-%S").unwrap(),
        datetime!(2026-09-18 13:02:03)
    );
    assert_eq!(
        parse_strftime("2026-09-18 13:02:03.123", "%Y-%m-%d %H:%M:%S%.f").unwrap(),
        datetime!(2026-09-18 13:02:03.123)
    );
    assert_eq!(
        parse_strftime("2026-09-18 13:02:03", "%Y-%m-%d %H:%M:%S%.f").unwrap(),
        datetime!(2026-09-18 13:02:03)
    );
    assert!(parse_strftime("2026-09-18T13:02:03.123456", "%Y-%m-%dT%H:%M:%S%.3f").is_none());
    assert!(parse_strftime("2026-09-18T13:02:03.123456", "%Y-%m-%dT%H:%M:%S%.9f").is_none());
    assert_eq!(
        parse_strftime("2026-09-18T13:02:03.123456789", "%Y-%m-%dT%H:%M:%S%.9f").unwrap(),
        datetime!(2026-09-18 13:02:03.123456789)
    );
}

#[test]
fn month_arithmetic_clamps_the_day() {
    let jan31 = date(2026, 1, 31).unwrap();
    assert_eq!(add_months(jan31, 1), date(2026, 2, 28));
    assert_eq!(add_months(jan31, -1), date(2025, 12, 31));
    assert_eq!(add_months(date(2024, 1, 31).unwrap(), 1), date(2024, 2, 29));
    assert_eq!(
        add_months(date(2026, 3, 15).unwrap(), 12),
        date(2027, 3, 15)
    );
    assert_eq!(
        add_months(date(2026, 3, 31).unwrap(), -1),
        date(2026, 2, 28)
    );
}

#[test]
fn unix_conversions_round_trip() {
    assert_eq!(
        from_unix(1_789_000_000, 5).unwrap().unix_timestamp(),
        1_789_000_000
    );
    assert_eq!(from_unix(1_789_000_000, 5).unwrap().nanosecond(), 5);
    assert_eq!(
        from_unix_millis(1_789_000_000_123)
            .unwrap()
            .unix_timestamp_nanos(),
        1_789_000_000_123_000_000
    );
    assert!(from_unix(i64::MAX, 0).is_none());
}

#[test]
fn serde_keeps_the_rfc3339_bytes() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq, Debug)]
    struct Record {
        #[serde(with = "serde_rfc3339")]
        at: OffsetDateTime,
        #[serde(with = "serde_rfc3339_option")]
        maybe: Option<OffsetDateTime>,
    }

    let record = Record {
        at: at(716_839_300),
        maybe: Some(datetime!(2026-01-09 17:53:13.716839300 +02:30)),
    };
    let json = serde_json::to_string(&record).unwrap();
    assert_eq!(
        json,
        r#"{"at":"2026-09-18T13:19:17.7168393Z","maybe":"2026-01-09T17:53:13.7168393+02:30"}"#
    );
    let decoded: Record = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, record);
    let missing: Record =
        serde_json::from_str(r#"{"at":"2026-09-18T13:19:17Z","maybe":null}"#).unwrap();
    assert_eq!(missing.at, at(0));
    assert_eq!(missing.maybe, None);
    let whole: Record =
        serde_json::from_str(r#"{"at":"2026-09-18T13:19:17+0000","maybe":null}"#).unwrap();
    assert_eq!(whole.at, at(0));
}
