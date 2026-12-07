//! Go-compatible instants on top of [`time`].
//!
//! The Brain records timestamps in formats pinned by the sealed Go oracle:
//! RFC3339 with `Z` or `±hh:mm`, variable sub-second precision, the
//! `time.String()` store rendering and Go's `RFC3339Nano`. Those spellings are
//! bytes in fixtures, transcripts and stored rows, so they are rendered here
//! once instead of at each call site.
//!
//! [`OffsetDateTime`] carries the offset an instant was spelled in, which is
//! what `DateTime<FixedOffset>` used to provide; equality and ordering compare
//! the instant, not the spelling.

use std::fmt;
use std::fmt::Write as _;
use time::{Date, Duration, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

/// A timestamp that does not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseTimeError {
    text: String,
}

impl ParseTimeError {
    fn new(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }

    fn invalid() -> Self {
        Self::new("input contains invalid characters")
    }

    fn too_short() -> Self {
        Self::new("premature end of input")
    }

    fn too_long() -> Self {
        Self::new("trailing input")
    }

    fn out_of_range() -> Self {
        Self::new("input is out of range")
    }
}

impl fmt::Display for ParseTimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl std::error::Error for ParseTimeError {}

/// The current instant in UTC.
#[must_use]
pub fn now() -> OffsetDateTime {
    OffsetDateTime::now_utc()
}

/// The process-local offset, falling back to UTC where the platform cannot
/// report one (the same fallback the previous clock type used).
#[must_use]
pub fn local_offset() -> UtcOffset {
    static OFFSET: std::sync::OnceLock<UtcOffset> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC))
}

/// The current instant in the process-local zone.
#[must_use]
pub fn now_local() -> OffsetDateTime {
    now().to_offset(local_offset())
}

/// Converts an instant into the process-local zone, resolving the offset at
/// that instant, so an event on the other side of a DST change keeps its own
/// calendar day instead of inheriting the scan clock's offset.
#[must_use]
pub fn local_at(value: OffsetDateTime) -> OffsetDateTime {
    let offset = UtcOffset::local_offset_at(value).unwrap_or_else(|_| local_offset());
    value.to_offset(offset)
}

/// Go's zero `time.Time`: 1 January of year 1, 00:00:00 UTC.
#[must_use]
pub fn go_zero() -> OffsetDateTime {
    OffsetDateTime::UNIX_EPOCH - Duration::days(719_162)
}

/// A calendar date, or `None` when the fields are out of range.
#[must_use]
pub fn date(year: i32, month: u32, day: u32) -> Option<Date> {
    Date::from_calendar_date(
        year,
        Month::try_from(u8::try_from(month).ok()?).ok()?,
        u8::try_from(day).ok()?,
    )
    .ok()
}

/// A local date and time, or `None` when the fields are out of range.
#[must_use]
pub fn naive(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    nanos: u32,
) -> Option<PrimitiveDateTime> {
    let date = date(year, month, day)?;
    let time = Time::from_hms_nano(
        u8::try_from(hour).ok()?,
        u8::try_from(minute).ok()?,
        u8::try_from(second).ok()?,
        nanos,
    )
    .ok()?;
    Some(PrimitiveDateTime::new(date, time))
}

/// `date` at `hour:minute:second.nanos`, or `None` when the time is invalid.
#[must_use]
pub fn at_time(
    date: Date,
    hour: u32,
    minute: u32,
    second: u32,
    nanos: u32,
) -> Option<PrimitiveDateTime> {
    let time = Time::from_hms_nano(
        u8::try_from(hour).ok()?,
        u8::try_from(minute).ok()?,
        u8::try_from(second).ok()?,
        nanos,
    )
    .ok()?;
    Some(PrimitiveDateTime::new(date, time))
}

/// Adds calendar months, clamping the day to the target month's length.
///
/// This is the month arithmetic the previous `Months` helper provided: the
/// 31st of January plus one month is the 28th or 29th of February.
#[must_use]
pub fn add_months(date: Date, months: i32) -> Option<Date> {
    let zero_based = i64::from(date.year()) * 12 + i64::from(u8::from(date.month()) - 1);
    let target = zero_based.checked_add(i64::from(months))?;
    let year = i32::try_from(target.div_euclid(12)).ok()?;
    let month = Month::try_from(u8::try_from(target.rem_euclid(12) + 1).ok()?).ok()?;
    let last = month.length(year);
    Date::from_calendar_date(year, month, date.day().min(last)).ok()
}

/// An instant from whole seconds and a nanosecond part, if representable.
#[must_use]
pub fn from_unix(seconds: i64, nanos: u32) -> Option<OffsetDateTime> {
    let seconds = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    seconds.replace_nanosecond(nanos).ok()
}

/// An instant from Unix milliseconds, if representable.
#[must_use]
pub fn from_unix_millis(millis: i64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000).ok()
}

#[derive(Clone, Copy)]
enum Precision {
    None,
    Fixed(usize),
    Auto,
}

/// Go's `time.RFC3339`: seconds precision, `Z` for UTC.
#[must_use]
pub fn rfc3339_secs(value: OffsetDateTime) -> String {
    render(value, Precision::None, true)
}

/// RFC3339 with exactly three sub-second digits.
#[must_use]
pub fn rfc3339_millis(value: OffsetDateTime) -> String {
    render(value, Precision::Fixed(3), true)
}

/// RFC3339 with exactly six sub-second digits.
#[must_use]
pub fn rfc3339_micros(value: OffsetDateTime) -> String {
    render(value, Precision::Fixed(6), true)
}

/// RFC3339 with exactly nine sub-second digits.
#[must_use]
pub fn rfc3339_nanos(value: OffsetDateTime) -> String {
    render(value, Precision::Fixed(9), true)
}

/// RFC3339 with the shortest sub-second spelling (0, 3, 6 or 9 digits).
#[must_use]
pub fn rfc3339_auto(value: OffsetDateTime) -> String {
    render(value, Precision::Auto, true)
}

/// RFC3339 with the shortest sub-second spelling and a numeric offset,
/// `+00:00` instead of `Z`.
#[must_use]
pub fn rfc3339_plain(value: OffsetDateTime) -> String {
    render(value, Precision::Auto, false)
}

/// Whole Unix milliseconds, truncating a finer fraction like `time.UnixMilli`.
#[must_use]
pub fn unix_millis(value: OffsetDateTime) -> i64 {
    i64::try_from(value.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

/// Go's `time.RFC3339Nano`: nine digits at most, trailing zeros trimmed.
#[must_use]
pub fn go_rfc3339_nano(value: OffsetDateTime) -> String {
    let mut out = String::with_capacity(35);
    write_date_time(&mut out, value);
    let nanos = value.nanosecond();
    if nanos != 0 {
        let digits = format!("{nanos:09}");
        let trimmed = digits.trim_end_matches('0');
        out.push('.');
        out.push_str(trimmed);
    }
    write_offset(&mut out, value.offset(), true);
    out
}

fn render(value: OffsetDateTime, precision: Precision, use_z: bool) -> String {
    let mut out = String::with_capacity(35);
    write_date_time(&mut out, value);
    let nanos = value.nanosecond();
    match precision {
        Precision::Fixed(digits) => write_fraction(&mut out, nanos, digits),
        Precision::Auto if nanos != 0 => {
            let digits = if nanos.is_multiple_of(1_000_000) {
                3
            } else if nanos.is_multiple_of(1_000) {
                6
            } else {
                9
            };
            write_fraction(&mut out, nanos, digits);
        }
        Precision::None | Precision::Auto => {}
    }
    write_offset(&mut out, value.offset(), use_z);
    out
}

fn write_date_time(out: &mut String, value: OffsetDateTime) {
    let year = value.year();
    if year < 0 {
        out.push('-');
        let _ = write!(out, "{:04}", year.unsigned_abs());
    } else {
        let _ = write!(out, "{year:04}");
    }
    let _ = write!(
        out,
        "-{:02}-{:02}T{:02}:{:02}:{:02}",
        u8::from(value.month()),
        value.day(),
        value.hour(),
        value.minute(),
        value.second()
    );
}

fn write_fraction(out: &mut String, nanos: u32, digits: usize) {
    let all = format!("{nanos:09}");
    out.push('.');
    out.push_str(&all[..digits.min(9)]);
}

fn write_offset(out: &mut String, offset: UtcOffset, use_z: bool) {
    if use_z && offset.is_utc() {
        out.push('Z');
        return;
    }
    write_numeric_offset(out, offset, true);
}

fn write_numeric_offset(out: &mut String, offset: UtcOffset, colon: bool) {
    let seconds = offset.whole_seconds();
    let minutes = seconds.unsigned_abs() / 60;
    let _ = write!(
        out,
        "{}{:02}{}{:02}",
        if seconds < 0 { '-' } else { '+' },
        minutes / 60,
        if colon { ":" } else { "" },
        minutes % 60
    );
}

/// Parses the RFC3339 form the previous parser accepted.
///
/// Accepts `T`, `t` or a space between date and time, `Z`, `z` or a `±hh:mm`
/// offset, and a `.` fraction of any length (only nine digits are kept).
///
/// # Errors
/// Returns [`ParseTimeError`] when the text is not such a timestamp.
///
/// # Panics
/// Never: every slice index is checked against the input length first.
pub fn parse_rfc3339(text: &str) -> Result<OffsetDateTime, ParseTimeError> {
    let bytes = text.as_bytes();
    if !text.is_ascii() {
        return Err(ParseTimeError::invalid());
    }
    if bytes.len() < 20 {
        return Err(ParseTimeError::too_short());
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(ParseTimeError::invalid());
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        bytes.get(range)?.iter().try_fold(0_u32, |value, byte| {
            byte.is_ascii_digit()
                .then(|| value * 10 + u32::from(byte - b'0'))
        })
    };
    let year = i32::try_from(number(0..4).ok_or_else(ParseTimeError::invalid)?)
        .map_err(|_| ParseTimeError::out_of_range())?;
    let month = number(5..7).ok_or_else(ParseTimeError::invalid)?;
    let day = number(8..10).ok_or_else(ParseTimeError::invalid)?;
    let hour = number(11..13).ok_or_else(ParseTimeError::invalid)?;
    let minute = number(14..16).ok_or_else(ParseTimeError::invalid)?;
    let second = number(17..19).ok_or_else(ParseTimeError::invalid)?;
    if hour > 23 || minute > 59 || second > 59 {
        return Err(ParseTimeError::out_of_range());
    }
    let mut rest = &bytes[19..];
    let mut nanos = 0_u32;
    if rest.first() == Some(&b'.') {
        let digits = rest[1..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits == 0 {
            return Err(ParseTimeError::invalid());
        }
        let kept = &rest[1..=digits.min(9)];
        let mut value: u32 = std::str::from_utf8(kept)
            .ok()
            .and_then(|digits| digits.parse().ok())
            .ok_or_else(ParseTimeError::invalid)?;
        for _ in kept.len()..9 {
            value *= 10;
        }
        nanos = value;
        rest = &rest[1 + digits..];
    }
    let offset = match rest {
        [b'Z' | b'z'] => UtcOffset::UTC,
        [] => return Err(ParseTimeError::too_short()),
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|byte| byte.is_ascii_digit()) =>
        {
            let hours = u32::from(h1 - b'0') * 10 + u32::from(h2 - b'0');
            let minutes = u32::from(m1 - b'0') * 10 + u32::from(m2 - b'0');
            if hours > 23 || minutes > 59 {
                return Err(ParseTimeError::out_of_range());
            }
            let seconds = i32::try_from(hours * 3600 + minutes * 60)
                .map_err(|_| ParseTimeError::out_of_range())?;
            UtcOffset::from_whole_seconds(if *sign == b'-' { -seconds } else { seconds })
                .map_err(|_| ParseTimeError::out_of_range())?
        }
        [sign @ (b'+' | b'-'), ..] if rest.len() < 6 => {
            let _ = sign;
            return Err(ParseTimeError::too_short());
        }
        _ if rest.len() > 6 || matches!(rest.first(), Some(b'Z' | b'z')) => {
            return Err(ParseTimeError::too_long());
        }
        _ => return Err(ParseTimeError::invalid()),
    };
    let date = date(year, month, day).ok_or_else(ParseTimeError::out_of_range)?;
    let time = Time::from_hms_nano(
        u8::try_from(hour).expect("bounded hour"),
        u8::try_from(minute).expect("bounded minute"),
        u8::try_from(second).expect("bounded second"),
        nanos,
    )
    .map_err(|_| ParseTimeError::out_of_range())?;
    Ok(PrimitiveDateTime::new(date, time).assume_offset(offset))
}

/// Parses an RFC2822 date such as an HTTP `Date` header.
///
/// # Errors
/// Returns [`ParseTimeError`] when the text is not an RFC2822 date.
pub fn parse_rfc2822(text: &str) -> Result<OffsetDateTime, ParseTimeError> {
    use time::format_description::well_known::Rfc2822;
    OffsetDateTime::parse(text, &Rfc2822).map_err(|_| ParseTimeError::invalid())
}

/// Parses the flexible spellings a `str::parse` fallback accepted: RFC3339
/// plus `+hhmm` offsets, a comma fraction and surrounding whitespace.
///
/// # Errors
/// Returns [`ParseTimeError`] when no spelling matches.
pub fn parse_flexible(text: &str) -> Result<OffsetDateTime, ParseTimeError> {
    if let Ok(value) = parse_rfc3339(text) {
        return Ok(value);
    }
    let trimmed = text.trim();
    if let Ok(value) = parse_rfc3339(trimmed) {
        return Ok(value);
    }
    let mut normalized: String = trimmed
        .chars()
        .map(|ch| match ch {
            ',' => '.',
            'z' => 'Z',
            other => other,
        })
        .collect();
    // Insert the missing colon of a `±hhmm` offset at the tail.
    let bytes = normalized.as_bytes().to_vec();
    if bytes.len() >= 5 {
        let sign = bytes[bytes.len() - 5];
        if matches!(sign, b'+' | b'-') && bytes[bytes.len() - 4..].iter().all(u8::is_ascii_digit) {
            let at = normalized.len() - 2;
            normalized.insert(at, ':');
        }
    }
    parse_rfc3339(&normalized)
}

/// Renders `value` with a `strftime`-style layout.
///
/// Supported directives: `%Y`, `%m`, `%d`, `%H`, `%M`, `%S`, `%z`, `%:z`,
/// `%f`, `%.f`, `%.Nf` and `%%`. Unknown directives are copied through.
#[must_use]
pub fn format_strftime(value: OffsetDateTime, layout: &str) -> String {
    let mut out = String::with_capacity(layout.len() + 12);
    let mut chars = layout.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('%') | None => out.push('%'),
            Some('Y') => {
                if value.year() < 0 {
                    out.push('-');
                    let _ = write!(out, "{:04}", value.year().unsigned_abs());
                } else {
                    let _ = write!(out, "{:04}", value.year());
                }
            }
            Some('m') => {
                let _ = write!(out, "{:02}", u8::from(value.month()));
            }
            Some('d') => {
                let _ = write!(out, "{:02}", value.day());
            }
            Some('H') => {
                let _ = write!(out, "{:02}", value.hour());
            }
            Some('M') => {
                let _ = write!(out, "{:02}", value.minute());
            }
            Some('S') => {
                let _ = write!(out, "{:02}", value.second());
            }
            Some('z') => write_numeric_offset(&mut out, value.offset(), false),
            Some(':') => {
                if chars.next() == Some('z') {
                    write_numeric_offset(&mut out, value.offset(), true);
                }
            }
            Some('f') => {
                let digits = format!("{:09}", value.nanosecond());
                out.push_str(digits.trim_end_matches('0'));
            }
            Some('.') => {
                let mut spec = String::new();
                while let Some(next) = chars.peek().copied() {
                    if next.is_ascii_digit() {
                        spec.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                if chars.next() != Some('f') {
                    continue;
                }
                let nanos = value.nanosecond();
                match spec.parse::<usize>() {
                    Ok(digits) => write_fraction(&mut out, nanos, digits),
                    Err(_) if nanos == 0 => {}
                    Err(_) => {
                        let digits = format!("{nanos:09}");
                        out.push('.');
                        out.push_str(digits.trim_end_matches('0'));
                    }
                }
            }
            Some(other) => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

/// Parses `text` with a `strftime`-style layout into a local date and time.
///
/// Supported directives: `%Y`, `%m`, `%d`, `%H`, `%M`, `%S`, `%.f`, `%.Nf`.
#[must_use]
#[allow(clippy::too_many_lines)] // One linear walk over the layout; splitting it would hide the cursor contract.
pub fn parse_strftime(text: &str, layout: &str) -> Option<PrimitiveDateTime> {
    let rest = text;
    let mut cursor = 0_usize;
    let (mut year, mut month, mut day) = (None, None, None);
    let (mut hour, mut minute, mut second, mut nanos) = (None, None, None, 0_u32);
    let bytes = layout.as_bytes();
    let mut index = 0_usize;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            if rest.as_bytes().get(cursor) != Some(&bytes[index]) {
                return None;
            }
            cursor += 1;
            index += 1;
            continue;
        }
        index += 1;
        match *bytes.get(index)? {
            b'%' => {
                if rest.as_bytes().get(cursor) != Some(&b'%') {
                    return None;
                }
                cursor += 1;
                index += 1;
            }
            b'Y' => {
                let (value, used) = parse_number(&rest[cursor..], 1, 4)?;
                year = Some(i32::try_from(value).ok()?);
                cursor += used;
                index += 1;
            }
            b'm' | b'd' | b'H' | b'M' | b'S' => {
                let (value, used) = parse_number(&rest[cursor..], 1, 2)?;
                cursor += used;
                match bytes[index] {
                    b'm' => month = Some(value),
                    b'd' => day = Some(u32::try_from(value).ok()?),
                    b'H' => hour = Some(u32::try_from(value).ok()?),
                    b'M' => minute = Some(u32::try_from(value).ok()?),
                    _ => second = Some(u32::try_from(value).ok()?),
                }
                index += 1;
            }
            b'.' => {
                index += 1;
                let mut digits = None;
                while let Some(next) = bytes.get(index).copied().filter(u8::is_ascii_digit) {
                    digits = Some(digits.unwrap_or(0_u32) * 10 + u32::from(next - b'0'));
                    index += 1;
                }
                if *bytes.get(index)? != b'f' {
                    return None;
                }
                index += 1;
                match digits {
                    None => {
                        if rest.as_bytes().get(cursor) == Some(&b'.') {
                            let taken = rest[cursor + 1..]
                                .bytes()
                                .take_while(u8::is_ascii_digit)
                                .count()
                                .min(9);
                            if taken == 0 {
                                return None;
                            }
                            nanos = scaled_nanos(&rest[cursor + 1..cursor + 1 + taken])?;
                            cursor += 1 + taken;
                        }
                    }
                    Some(required) => {
                        if rest.as_bytes().get(cursor) != Some(&b'.') {
                            return None;
                        }
                        let required = required as usize;
                        let taken = rest[cursor + 1..]
                            .bytes()
                            .take_while(u8::is_ascii_digit)
                            .count();
                        if taken != required {
                            return None;
                        }
                        nanos = scaled_nanos(&rest[cursor + 1..cursor + 1 + required])?;
                        cursor += 1 + required;
                    }
                }
            }
            _ => return None,
        }
    }
    if cursor != rest.len() {
        return None;
    }
    let value = naive(
        year?,
        u32::try_from(month?).ok()?,
        day?,
        hour.unwrap_or(0),
        minute.unwrap_or(0),
        second.unwrap_or(0),
        nanos,
    )?;
    Some(value)
}

fn parse_number(text: &str, min: usize, max: usize) -> Option<(u64, usize)> {
    let taken = text.bytes().take_while(u8::is_ascii_digit).count();
    if taken < min || taken > max {
        return None;
    }
    Some((text[..taken].parse().ok()?, taken))
}

fn scaled_nanos(digits: &str) -> Option<u32> {
    let kept = &digits[..digits.len().min(9)];
    let mut value: u32 = kept.parse().ok()?;
    for _ in kept.len()..9 {
        value *= 10;
    }
    Some(value)
}

/// The `UTC` instant for `year-month-day hour:minute:second`.
#[must_use]
pub fn utc(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<OffsetDateTime> {
    Some(naive(year, month, day, hour, minute, second, 0)?.assume_utc())
}

/// Serde helpers that keep a timestamp field's bytes identical to RFC3339.
pub mod serde_rfc3339 {
    use super::{go_rfc3339_nano, parse_flexible};
    use serde::{Deserialize, Deserializer, Serializer};
    use time::OffsetDateTime;

    /// Serializes with the shortest RFC3339 spelling and `Z` for UTC.
    ///
    /// # Errors
    /// Returns the serializer's error.
    pub fn serialize<S: Serializer>(
        value: &OffsetDateTime,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&go_rfc3339_nano(*value))
    }

    /// Deserializes any flexible RFC3339 spelling.
    ///
    /// # Errors
    /// Returns a serde error when the text is not a timestamp.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<OffsetDateTime, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_flexible(&text).map_err(serde::de::Error::custom)
    }
}

/// Serde helpers for an optional timestamp field.
pub mod serde_rfc3339_option {
    use super::{go_rfc3339_nano, parse_flexible};
    use serde::{Deserialize, Deserializer, Serializer};
    use time::OffsetDateTime;

    /// Serializes `Some` with the shortest RFC3339 spelling, `None` as null.
    ///
    /// # Errors
    /// Returns the serializer's error.
    pub fn serialize<S: Serializer>(
        value: &Option<OffsetDateTime>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.serialize_some(&go_rfc3339_nano(*value)),
            None => serializer.serialize_none(),
        }
    }

    /// Deserializes an optional timestamp.
    ///
    /// # Errors
    /// Returns a serde error when the text is not a timestamp.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<OffsetDateTime>, D::Error> {
        let text = Option::<String>::deserialize(deserializer)?;
        match text {
            Some(text) => parse_flexible(&text)
                .map(Some)
                .map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
#[path = "go_time_tests.rs"]
mod go_time_tests;
