//! Local dictation history view with date grouping, live search, explicit
//! copy/replay actions, migrated legacy entry support and retention controls.
//!
//! Privacy:
//! - Transcript (`text`) and raw speech (`raw`) fields are redacted in `Debug`
//!   output so speech never leaks into logs or test failure diagnostics.
//! - Accessibility metadata (`accessible_nodes`) and status notifications use
//!   only static copy and non-sensitive metadata (time, word count, model/app
//!   labels)—never raw transcript text or search queries.
//! - Copy and Replay actions are strictly explicit user-triggered callbacks;
//!   nothing is ever copied or replayed automatically.
//! - Turning history off hides existing entries without deleting them until
//!   the user re-enables history, retention expires them, or the user confirms
//!   Clear History.

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState},
    controls::{Button, ButtonVariant, TextField, TextFieldState},
    feedback::{
        DialogState, ModalDialog, NotificationBanner, NotificationCenter, NotificationSeverity,
        ServiceFailure,
    },
    preferences::GeneralPreferences,
    theme::{StyledText, Theme},
};
use gpui::{
    App, Context, FocusHandle, Render, SharedString, Subscription, Window, div, prelude::*, px,
};
use std::{
    collections::HashMap,
    fmt,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

/// Supported migrated history schema version, matching `tools/migrate.py`.
pub const HISTORY_SCHEMA_VERSION: u32 = 1;
/// Maximum displayed character count before truncating a history preview row,
/// matching `src/dashboard.h`.
pub const MAX_PREVIEW_CHARS: usize = 360;

const SECONDS_PER_DAY: i64 = 86_400;

type NavCallback = Rc<dyn Fn(&mut Window, &mut App)>;
type EntryActionCallback =
    Rc<dyn Fn(&HistoryEntry, &mut Window, &mut App) -> Result<(), ServiceFailure>>;
type ClearCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Gregorian calendar date (`year-month-day`) in the viewer's local/reference
/// timezone offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CivilDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl CivilDate {
    /// Convert a UTC Unix timestamp (seconds) plus timezone offset (seconds
    /// east of UTC) into a local [`CivilDate`].
    pub fn from_unix_seconds(unix_seconds: i64, utc_offset_seconds: i32) -> Self {
        let shifted = unix_seconds.saturating_add(i64::from(utc_offset_seconds));
        let days = shifted.div_euclid(SECONDS_PER_DAY);
        civil_from_days(days)
    }

    /// Days since 1970-01-01 (proleptic Gregorian calendar).
    pub fn days_since_epoch(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// Format as `"April 12, 2026"`, matching macOS long date style.
    pub fn format_long(self) -> String {
        let month_name = match self.month {
            1 => "January",
            2 => "February",
            3 => "March",
            4 => "April",
            5 => "May",
            6 => "June",
            7 => "July",
            8 => "August",
            9 => "September",
            10 => "October",
            11 => "November",
            12 => "December",
            _ => "Unknown",
        };
        format!("{month_name} {}, {}", self.day, self.year)
    }
}

/// Howard Hinnant's civil-from-days algorithm (proleptic Gregorian calendar).
fn civil_from_days(days_since_epoch: i64) -> CivilDate {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = (y + i64::from(m <= 2)) as i32;
    CivilDate {
        year,
        month: m as u8,
        day: d as u8,
    }
}

/// Howard Hinnant's days-from-civil algorithm (proleptic Gregorian calendar).
fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64; // [0, 399]
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Format the local time of day as `"2:05 PM"` / `"12:30 AM"`.
pub fn format_time_of_day(unix_seconds: i64, utc_offset_seconds: i32) -> String {
    let shifted = unix_seconds.saturating_add(i64::from(utc_offset_seconds));
    let secs_in_day = shifted.rem_euclid(SECONDS_PER_DAY);
    let hour24 = (secs_in_day / 3600) as u32;
    let minute = ((secs_in_day % 3600) / 60) as u32;
    let (hour12, period) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        _ => (hour24 - 12, "PM"),
    };
    format!("{hour12}:{minute:02} {period}")
}

/// Chronological date heading bucket for grouped history entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateBucket {
    Today,
    Yesterday,
    Earlier(CivilDate),
}

impl DateBucket {
    pub fn classify(entry_date: CivilDate, today: CivilDate) -> Self {
        let delta = today.days_since_epoch() - entry_date.days_since_epoch();
        match delta {
            0 => Self::Today,
            1 => Self::Yesterday,
            _ => Self::Earlier(entry_date),
        }
    }

    pub fn heading(self) -> String {
        match self {
            Self::Today => "Today".to_owned(),
            Self::Yesterday => "Yesterday".to_owned(),
            Self::Earlier(date) => date.format_long(),
        }
    }

    pub fn selector_slug(self) -> String {
        match self {
            Self::Today => "today".to_owned(),
            Self::Yesterday => "yesterday".to_owned(),
            Self::Earlier(date) => format!("{:04}-{:02}-{:02}", date.year, date.month, date.day),
        }
    }
}

/// One saved or migrated dictation history entry.
///
/// `Debug` redacts `text` and `raw` so transcripts are never leaked into logs
/// or assertion output.
#[derive(Clone, PartialEq)]
pub struct HistoryEntry {
    pub id: u64,
    pub timestamp_secs: i64,
    pub text: String,
    pub raw: Option<String>,
    pub word_count: u64,
    pub seconds: Option<f64>,
    pub decode: Option<f64>,
    pub cleanup: Option<f64>,
    pub model: Option<String>,
    pub language: Option<String>,
    pub app: Option<String>,
    pub file: bool,
    pub migrated: bool,
}

impl HistoryEntry {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(id: u64, timestamp_secs: i64, text: impl Into<String>) -> Self {
        let text = text.into();
        let word_count = count_words(&text);
        Self {
            id,
            timestamp_secs,
            text,
            raw: None,
            word_count,
            seconds: None,
            decode: None,
            cleanup: None,
            model: None,
            language: None,
            app: None,
            file: false,
            migrated: false,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_raw(mut self, raw: impl Into<String>) -> Self {
        self.raw = Some(raw.into());
        self
    }

    #[allow(dead_code)]
    pub fn with_duration(mut self, seconds: f64) -> Self {
        if seconds.is_finite() && seconds >= 0.0 {
            self.seconds = Some(seconds);
        }
        self
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let value = model.into();
        if !value.trim().is_empty() {
            self.model = Some(value);
        }
        self
    }

    #[allow(dead_code)]
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        let value = language.into();
        if !value.trim().is_empty() {
            self.language = Some(value);
        }
        self
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_app(mut self, app: impl Into<String>) -> Self {
        let value = app.into();
        if !value.trim().is_empty() {
            self.app = Some(value);
        }
        self
    }

    #[allow(dead_code)]
    pub fn with_file(mut self, file: bool) -> Self {
        self.file = file;
        self
    }

    #[allow(dead_code)]
    pub fn with_migrated(mut self, migrated: bool) -> Self {
        self.migrated = migrated;
        self
    }

    /// Truncated preview matching `src/dashboard.h` (up to 360 characters).
    pub fn preview_text(&self) -> String {
        let mut chars = self.text.chars();
        let prefix: String = chars.by_ref().take(MAX_PREVIEW_CHARS).collect();
        if chars.next().is_some() {
            format!("{prefix}…")
        } else {
            prefix
        }
    }

    /// Case-insensitive match against transcript, raw text, app, model, or language.
    pub fn matches_query(&self, trimmed_lower_query: &str) -> bool {
        if trimmed_lower_query.is_empty() {
            return true;
        }
        if self.text.to_lowercase().contains(trimmed_lower_query) {
            return true;
        }
        for optional in [&self.raw, &self.app, &self.model, &self.language] {
            if let Some(value) = optional
                && value.to_lowercase().contains(trimmed_lower_query)
            {
                return true;
            }
        }
        false
    }

    /// Non-sensitive metadata summary suitable for captions and accessibility
    /// descriptions. Never includes transcript or raw speech text.
    pub fn metadata_summary(&self, utc_offset_seconds: i32) -> String {
        let mut parts = vec![
            format_time_of_day(self.timestamp_secs, utc_offset_seconds),
            if self.word_count == 1 {
                "1 word".to_owned()
            } else {
                format!("{} words", self.word_count)
            },
        ];
        if let Some(seconds) = self.seconds
            && seconds.is_finite()
            && seconds >= 0.0
        {
            parts.push(format!("{seconds:.1}s"));
        }
        if let Some(app) = &self.app {
            parts.push(app.clone());
        }
        if let Some(model) = &self.model {
            parts.push(model.clone());
        }
        if self.file {
            parts.push("Imported".to_owned());
        }
        if self.migrated {
            parts.push("Migrated".to_owned());
        }
        parts.join(" • ")
    }
}

impl fmt::Debug for HistoryEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HistoryEntry")
            .field("id", &self.id)
            .field("timestamp_secs", &self.timestamp_secs)
            .field("text", &"<redacted>")
            .field("raw", &self.raw.as_ref().map(|_| "<redacted>"))
            .field("word_count", &self.word_count)
            .field("seconds", &self.seconds)
            .field("decode", &self.decode)
            .field("cleanup", &self.cleanup)
            .field("model", &self.model)
            .field("language", &self.language)
            .field("app", &self.app)
            .field("file", &self.file)
            .field("migrated", &self.migrated)
            .finish()
    }
}

fn count_words(text: &str) -> u64 {
    text.split_whitespace().count() as u64
}

/// Redacted error returned when parsing or loading migrated history records.
/// Never embeds raw transcript text or filesystem paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryLoadError {
    InvalidFormat,
    UnsupportedVersion,
    InvalidEntry,
}

impl HistoryLoadError {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn to_service_failure(self) -> ServiceFailure {
        match self {
            Self::InvalidFormat => ServiceFailure::OperationFailed {
                code: "history_invalid_format",
                title: "Migrated history is unreadable",
                message: "Voxa could not read the migrated history payload.",
                retry: None,
            },
            Self::UnsupportedVersion => ServiceFailure::OperationFailed {
                code: "history_unsupported_version",
                title: "Unsupported history version",
                message: "The migrated history payload uses an unsupported schema version.",
                retry: None,
            },
            Self::InvalidEntry => ServiceFailure::OperationFailed {
                code: "history_invalid_entry",
                title: "Invalid history entry",
                message: "One or more migrated history entries failed validation.",
                retry: None,
            },
        }
    }
}

/// Parse a migrated legacy history JSON document (`{"version": 1, "entries": [...]}`),
/// validating every invariant enforced by `tools/migrate.py` (#105).
///
/// Each entry supports:
/// - `text` (required string)
/// - `date` (required Unix epoch integer/float seconds or ISO-8601 UTC string)
/// - `raw`, `model`, `language`, `app` (optional strings)
/// - `seconds`, `decode`, `cleanup` (optional finite numbers; `decode == -1`
///   is permitted only when `file == true`, matching live meeting entries)
/// - `file` (optional bool)
/// - `word_count` (optional non-negative integer; defaults to word count of `text`)
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_migrated_history_json(
    input: &str,
    starting_id: u64,
) -> Result<Vec<HistoryEntry>, HistoryLoadError> {
    let mut scanner = JsonScanner::new(input);
    let root = scanner.parse_value()?;
    scanner.skip_ws();
    if scanner.pos != scanner.bytes.len() {
        return Err(HistoryLoadError::InvalidFormat);
    }
    let JsonValue::Object(fields) = root else {
        return Err(HistoryLoadError::InvalidFormat);
    };

    let mut version: Option<i64> = None;
    let mut raw_entries: Option<Vec<JsonValue>> = None;
    for (key, value) in fields {
        match key.as_str() {
            "version" => match value {
                JsonValue::Int(v) => version = Some(v),
                _ => return Err(HistoryLoadError::InvalidFormat),
            },
            "entries" => match value {
                JsonValue::Array(items) => raw_entries = Some(items),
                _ => return Err(HistoryLoadError::InvalidFormat),
            },
            _ => {}
        }
    }

    match version {
        Some(v) if v == i64::from(HISTORY_SCHEMA_VERSION) => {}
        Some(_) => return Err(HistoryLoadError::UnsupportedVersion),
        None => return Err(HistoryLoadError::InvalidFormat),
    }

    let items = raw_entries.ok_or(HistoryLoadError::InvalidFormat)?;
    let mut entries = Vec::with_capacity(items.len());
    let mut next_id = starting_id.max(1);

    for item in items {
        let JsonValue::Object(map) = item else {
            return Err(HistoryLoadError::InvalidEntry);
        };
        let mut text: Option<String> = None;
        let mut timestamp_secs: Option<i64> = None;
        let mut raw: Option<String> = None;
        let mut model: Option<String> = None;
        let mut language: Option<String> = None;
        let mut app: Option<String> = None;
        let mut seconds: Option<f64> = None;
        let mut decode: Option<f64> = None;
        let mut cleanup: Option<f64> = None;
        let mut file = false;
        let mut explicit_word_count: Option<u64> = None;

        for (key, value) in map {
            match key.as_str() {
                "text" => match value {
                    JsonValue::Str(s) => text = Some(s),
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                "date" => match value {
                    JsonValue::Int(ts) => timestamp_secs = Some(ts),
                    JsonValue::Float(ts) if ts.is_finite() => timestamp_secs = Some(ts as i64),
                    JsonValue::Str(iso) => {
                        timestamp_secs =
                            Some(parse_iso8601_utc(&iso).ok_or(HistoryLoadError::InvalidEntry)?);
                    }
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                "raw" => match value {
                    JsonValue::Str(s) => raw = Some(s),
                    JsonValue::Null => {}
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                "model" => match value {
                    JsonValue::Str(s) => {
                        if !s.trim().is_empty() {
                            model = Some(s);
                        }
                    }
                    JsonValue::Null => {}
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                "language" => match value {
                    JsonValue::Str(s) => {
                        if !s.trim().is_empty() {
                            language = Some(s);
                        }
                    }
                    JsonValue::Null => {}
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                "app" => match value {
                    JsonValue::Str(s) => {
                        if !s.trim().is_empty() {
                            app = Some(s);
                        }
                    }
                    JsonValue::Null => {}
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                "seconds" => seconds = Some(expect_finite_f64(value)?),
                "decode" => decode = Some(expect_finite_f64(value)?),
                "cleanup" => cleanup = Some(expect_finite_f64(value)?),
                "file" => match value {
                    JsonValue::Bool(flag) => file = flag,
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                "word_count" => match value {
                    JsonValue::Int(n) if n >= 0 => explicit_word_count = Some(n as u64),
                    _ => return Err(HistoryLoadError::InvalidEntry),
                },
                _ => {}
            }
        }

        let text = text.ok_or(HistoryLoadError::InvalidEntry)?;
        let timestamp_secs = timestamp_secs.ok_or(HistoryLoadError::InvalidEntry)?;

        // Enforce tools/migrate.py numeric timing invariants.
        if let Some(v) = seconds
            && v < 0.0
        {
            return Err(HistoryLoadError::InvalidEntry);
        }
        if let Some(v) = cleanup
            && v < 0.0
        {
            return Err(HistoryLoadError::InvalidEntry);
        }
        if let Some(v) = decode {
            let live_meeting_sentinel = file && (v - (-1.0)).abs() < f64::EPSILON;
            if !live_meeting_sentinel && v < 0.0 {
                return Err(HistoryLoadError::InvalidEntry);
            }
        }

        let word_count = explicit_word_count.unwrap_or_else(|| count_words(&text));
        entries.push(HistoryEntry {
            id: next_id,
            timestamp_secs,
            text,
            raw,
            word_count,
            seconds,
            decode,
            cleanup,
            model,
            language,
            app,
            file,
            migrated: true,
        });
        next_id = next_id.saturating_add(1);
    }

    Ok(entries)
}

#[cfg_attr(not(test), allow(dead_code))]
fn expect_finite_f64(value: JsonValue) -> Result<f64, HistoryLoadError> {
    match value {
        JsonValue::Int(n) => Ok(n as f64),
        JsonValue::Float(f) if f.is_finite() => Ok(f),
        _ => Err(HistoryLoadError::InvalidEntry),
    }
}

/// Parse an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS[Z]`) into Unix seconds.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_iso8601_utc(input: &str) -> Option<i64> {
    let trimmed = input.strip_suffix('Z').unwrap_or(input);
    let (date_part, time_part) = trimmed.split_once('T')?;
    let mut date_iter = date_part.split('-');
    let year: i32 = date_iter.next()?.parse().ok()?;
    let month: u8 = date_iter.next()?.parse().ok()?;
    let day: u8 = date_iter.next()?.parse().ok()?;
    if date_iter.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let time_core = time_part.split('.').next()?;
    let mut time_iter = time_core.split(':');
    let hour: i64 = time_iter.next()?.parse().ok()?;
    let minute: i64 = time_iter.next()?.parse().ok()?;
    let second: i64 = time_iter.next()?.parse().ok()?;
    if time_iter.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    // Round-trip check rejects invalid dates like February 30.
    let verified = civil_from_days(days);
    if verified.year != year || verified.month != month || verified.day != day {
        return None;
    }
    Some(days * SECONDS_PER_DAY + hour * 3600 + minute * 60 + second)
}

#[cfg_attr(not(test), allow(dead_code))]
enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

#[cfg_attr(not(test), allow(dead_code))]
struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

#[cfg_attr(not(test), allow(dead_code))]
impl<'a> JsonScanner<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\n' | b'\r' | b'\t') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), HistoryLoadError> {
        self.skip_ws();
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(HistoryLoadError::InvalidFormat)
        }
    }

    fn parse_string(&mut self) -> Result<String, HistoryLoadError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(&escaped) = self.bytes.get(self.pos) else {
                        return Err(HistoryLoadError::InvalidFormat);
                    };
                    self.pos += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let ch = char::from_u32(u32::from(code))
                                .ok_or(HistoryLoadError::InvalidFormat)?;
                            out.push(ch);
                        }
                        _ => return Err(HistoryLoadError::InvalidFormat),
                    }
                }
                b if b < 0x20 => return Err(HistoryLoadError::InvalidFormat),
                _ => {
                    let rest = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| HistoryLoadError::InvalidFormat)?;
                    let ch = rest.chars().next().ok_or(HistoryLoadError::InvalidFormat)?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err(HistoryLoadError::InvalidFormat)
    }

    fn parse_hex4(&mut self) -> Result<u16, HistoryLoadError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(HistoryLoadError::InvalidFormat);
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| HistoryLoadError::InvalidFormat)?;
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| HistoryLoadError::InvalidFormat)
    }

    fn parse_number(&mut self) -> Result<JsonValue, HistoryLoadError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(HistoryLoadError::InvalidFormat);
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(HistoryLoadError::InvalidFormat);
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(HistoryLoadError::InvalidFormat);
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| HistoryLoadError::InvalidFormat)?;
        if is_float {
            let value = slice
                .parse::<f64>()
                .map_err(|_| HistoryLoadError::InvalidFormat)?;
            if !value.is_finite() {
                return Err(HistoryLoadError::InvalidFormat);
            }
            Ok(JsonValue::Float(value))
        } else {
            let value = slice
                .parse::<i64>()
                .map_err(|_| HistoryLoadError::InvalidFormat)?;
            Ok(JsonValue::Int(value))
        }
    }

    fn parse_array(&mut self) -> Result<Vec<JsonValue>, HistoryLoadError> {
        self.expect_byte(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(items);
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(items);
                }
                _ => return Err(HistoryLoadError::InvalidFormat),
            }
        }
    }

    fn parse_object(&mut self) -> Result<Vec<(String, JsonValue)>, HistoryLoadError> {
        self.expect_byte(b'{')?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(fields);
        }
        loop {
            let key = self.parse_string()?;
            self.expect_byte(b':')?;
            let value = self.parse_value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(fields);
                }
                _ => return Err(HistoryLoadError::InvalidFormat),
            }
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, HistoryLoadError> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.parse_string().map(JsonValue::Str),
            Some(b'[') => self.parse_array().map(JsonValue::Array),
            Some(b'{') => self.parse_object().map(JsonValue::Object),
            Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Ok(JsonValue::Bool(true))
            }
            Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Ok(JsonValue::Bool(false))
            }
            Some(b'n') if self.bytes[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(JsonValue::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err(HistoryLoadError::InvalidFormat),
        }
    }
}

/// History retention settings mirrored from [`GeneralPreferences`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryRetention {
    pub save_history: bool,
    pub save_raw: bool,
    pub history_limit: u16,
    pub history_days: u16,
}

impl Default for HistoryRetention {
    fn default() -> Self {
        Self::from_preferences(&GeneralPreferences::default())
    }
}

impl HistoryRetention {
    pub const fn from_preferences(prefs: &GeneralPreferences) -> Self {
        Self {
            save_history: prefs.save_history,
            save_raw: prefs.save_raw,
            history_limit: prefs.history_limit,
            history_days: prefs.history_days,
        }
    }

    /// Short human-readable summary of active retention limits.
    pub fn summary_label(self) -> String {
        if !self.save_history {
            return "Saving off".to_owned();
        }
        let age = match self.history_days {
            0 => "no age limit".to_owned(),
            1 => "last 24 hours".to_owned(),
            days => format!("last {days} days"),
        };
        format!("Up to {} entries • {age}", self.history_limit)
    }
}

/// One date-grouped section of history entries, ordered newest-first.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryDateGroup {
    pub bucket: DateBucket,
    pub heading: String,
    pub entries: Vec<HistoryEntry>,
}

/// Empty-state classification for [`HistoryView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryEmptyState {
    /// Local history saving is disabled in Settings. Existing entries remain
    /// hidden until re-enabled or cleared.
    Disabled { retained_entries: usize },
    /// History is enabled and the user has an active search query with 0 matches.
    NoMatches,
    /// History is enabled and no saved dictations exist.
    NoDictations,
}

/// Last explicit user action confirmed on a specific entry row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryActionFeedback {
    Copied(u64),
    Replayed(u64),
}

/// Pure, testable state model for the migrated History view.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryState {
    pub retention: HistoryRetention,
    pub entries: Vec<HistoryEntry>,
    pub reference_now_secs: i64,
    pub utc_offset_seconds: i32,
}

impl Default for HistoryState {
    fn default() -> Self {
        Self {
            retention: HistoryRetention::default(),
            entries: Vec::new(),
            reference_now_secs: current_unix_seconds(),
            utc_offset_seconds: 0,
        }
    }
}

impl HistoryState {
    pub fn with_retention(retention: HistoryRetention) -> Self {
        Self {
            retention,
            ..Default::default()
        }
    }

    /// Sort entries newest-first (timestamp descending, then id descending)
    /// and apply the active age cutoff (`history_days`) and entry limit
    /// (`history_limit`). Returns the count of pruned entries.
    pub fn prune(&mut self) -> usize {
        let before = self.entries.len();
        self.entries.sort_by(|a, b| {
            b.timestamp_secs
                .cmp(&a.timestamp_secs)
                .then(b.id.cmp(&a.id))
        });

        if self.retention.history_days > 0 {
            let cutoff = self
                .reference_now_secs
                .saturating_sub(i64::from(self.retention.history_days) * SECONDS_PER_DAY);
            self.entries.retain(|entry| entry.timestamp_secs >= cutoff);
        }

        let limit = usize::from(self.retention.history_limit);
        if self.entries.len() > limit {
            self.entries.truncate(limit);
        }

        before.saturating_sub(self.entries.len())
    }

    /// Record a new dictation respecting `save_history`, `save_raw`, age and
    /// count retention settings. Returns `true` if the entry was saved.
    pub fn record_entry(&mut self, mut entry: HistoryEntry) -> bool {
        if !self.retention.save_history {
            return false;
        }
        if !self.retention.save_raw {
            entry.raw = None;
        }
        self.entries.push(entry);
        self.prune();
        true
    }

    /// Load migrated legacy entries (#105) and apply current age/count retention
    /// without discarding existing non-duplicate entries.
    pub fn import_migrated_entries(&mut self, migrated: Vec<HistoryEntry>) -> usize {
        let mut added = 0;
        for entry in migrated {
            if !self.entries.iter().any(|existing| existing.id == entry.id) {
                self.entries.push(entry);
                added += 1;
            }
        }
        self.prune();
        added
    }

    /// Update retention settings (for example, from `GeneralPreferencesView`)
    /// and immediately prune entries that exceed the updated age or count limit.
    ///
    /// Turning `save_history` off stops new saves without deleting existing
    /// entries, matching `tools/migrate.py` and `src/dashboard.h`.
    pub fn apply_retention(&mut self, retention: HistoryRetention) -> usize {
        self.retention = retention;
        self.prune()
    }

    /// Clear all saved history entries and return the number removed.
    pub fn clear(&mut self) -> usize {
        let removed = self.entries.len();
        self.entries.clear();
        removed
    }

    /// Group entries matching `query` chronologically by date bucket (`Today`,
    /// `Yesterday`, earlier formatted dates), newest-first within each group.
    ///
    /// Returns an empty list when history saving is disabled so retained
    /// entries stay hidden for privacy.
    pub fn grouped_entries(&self, query: &str) -> Vec<HistoryDateGroup> {
        if !self.retention.save_history {
            return Vec::new();
        }
        let trimmed_lower = query.trim().to_lowercase();
        let today = CivilDate::from_unix_seconds(self.reference_now_secs, self.utc_offset_seconds);

        let mut matching: Vec<HistoryEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.matches_query(&trimmed_lower))
            .cloned()
            .collect();
        matching.sort_by(|a, b| {
            b.timestamp_secs
                .cmp(&a.timestamp_secs)
                .then(b.id.cmp(&a.id))
        });

        let mut groups: Vec<HistoryDateGroup> = Vec::new();
        for entry in matching {
            let entry_date =
                CivilDate::from_unix_seconds(entry.timestamp_secs, self.utc_offset_seconds);
            let bucket = DateBucket::classify(entry_date, today);
            if let Some(last) = groups.last_mut()
                && last.bucket == bucket
            {
                last.entries.push(entry);
            } else {
                groups.push(HistoryDateGroup {
                    bucket,
                    heading: bucket.heading(),
                    entries: vec![entry],
                });
            }
        }
        groups
    }

    /// Determine which empty state should be displayed for `query`, or `None`
    /// when at least one visible entry matches.
    pub fn empty_state(&self, query: &str) -> Option<HistoryEmptyState> {
        if !self.retention.save_history {
            return Some(HistoryEmptyState::Disabled {
                retained_entries: self.entries.len(),
            });
        }
        if self.entries.is_empty() {
            return Some(HistoryEmptyState::NoDictations);
        }
        let trimmed_lower = query.trim().to_lowercase();
        let has_match = self
            .entries
            .iter()
            .any(|entry| entry.matches_query(&trimmed_lower));
        if has_match {
            None
        } else if !trimmed_lower.is_empty() {
            Some(HistoryEmptyState::NoMatches)
        } else {
            Some(HistoryEmptyState::NoDictations)
        }
    }
}

fn current_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn clear_history_dialog() -> DialogState {
    DialogState::destructive(
        "history-clear-dialog",
        "Clear saved dictations?",
        "This deletes all saved text. The last replay remains in memory.",
        "Clear history",
    )
}

/// GPUI view for browsing, searching, copying, replaying and clearing local
/// dictation history.
pub struct HistoryView {
    theme: Theme,
    state: HistoryState,
    search_field: TextFieldState,
    notifications: NotificationCenter,
    last_feedback: Option<EntryActionFeedback>,
    clear_dialog: Option<DialogState>,
    dialog_return_focus: Option<FocusHandle>,
    on_copy: Option<EntryActionCallback>,
    on_replay: Option<EntryActionCallback>,
    on_enable_history: Option<NavCallback>,
    on_open_settings: Option<NavCallback>,
    on_cleared: Option<ClearCallback>,
    search_focus: FocusHandle,
    clear_search_focus: FocusHandle,
    open_settings_focus: FocusHandle,
    clear_all_focus: FocusHandle,
    enable_history_focus: FocusHandle,
    empty_clear_search_focus: FocusHandle,
    dialog_confirm_focus: FocusHandle,
    dialog_cancel_focus: FocusHandle,
    entry_copy_focus: HashMap<u64, FocusHandle>,
    entry_replay_focus: HashMap<u64, FocusHandle>,
    last_focus: FocusHandle,
    _focus_subscriptions: Vec<Subscription>,
}

impl HistoryView {
    pub fn new(
        theme: Theme,
        initial_state: HistoryState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_focus = cx.focus_handle().tab_stop(true);
        let clear_search_focus = cx.focus_handle().tab_stop(true);
        let open_settings_focus = cx.focus_handle().tab_stop(true);
        let clear_all_focus = cx.focus_handle().tab_stop(true);
        let enable_history_focus = cx.focus_handle().tab_stop(true);
        let empty_clear_search_focus = cx.focus_handle().tab_stop(true);
        let dialog_confirm_focus = cx.focus_handle().tab_stop(true);
        let dialog_cancel_focus = cx.focus_handle().tab_stop(true);

        let tracked = [
            search_focus.clone(),
            clear_search_focus.clone(),
            open_settings_focus.clone(),
            clear_all_focus.clone(),
            enable_history_focus.clone(),
            empty_clear_search_focus.clone(),
        ];
        let mut focus_subscriptions = Vec::with_capacity(tracked.len());
        for handle in tracked {
            let remembered = handle.clone();
            focus_subscriptions.push(cx.on_focus(&handle, window, move |this: &mut Self, _, _| {
                this.last_focus = remembered.clone();
            }));
        }

        let last_focus = if initial_state.retention.save_history {
            search_focus.clone()
        } else {
            enable_history_focus.clone()
        };

        let mut view = Self {
            theme,
            state: initial_state,
            search_field: TextFieldState::default(),
            notifications: NotificationCenter::default(),
            last_feedback: None,
            clear_dialog: None,
            dialog_return_focus: None,
            on_copy: None,
            on_replay: None,
            on_enable_history: None,
            on_open_settings: None,
            on_cleared: None,
            search_focus,
            clear_search_focus,
            open_settings_focus,
            clear_all_focus,
            enable_history_focus,
            empty_clear_search_focus,
            dialog_confirm_focus,
            dialog_cancel_focus,
            entry_copy_focus: HashMap::new(),
            entry_replay_focus: HashMap::new(),
            last_focus,
            _focus_subscriptions: focus_subscriptions,
        };
        view.sync_entry_focus_handles(cx);
        view
    }

    fn sync_entry_focus_handles(&mut self, cx: &mut Context<Self>) {
        self.entry_copy_focus
            .retain(|id, _| self.state.entries.iter().any(|e| e.id == *id));
        self.entry_replay_focus
            .retain(|id, _| self.state.entries.iter().any(|e| e.id == *id));
        for entry in &self.state.entries {
            self.entry_copy_focus
                .entry(entry.id)
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
            self.entry_replay_focus
                .entry(entry.id)
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_on_copy(
        &mut self,
        listener: impl Fn(&HistoryEntry, &mut Window, &mut App) -> Result<(), ServiceFailure> + 'static,
    ) {
        self.on_copy = Some(Rc::new(listener));
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_on_replay(
        &mut self,
        listener: impl Fn(&HistoryEntry, &mut Window, &mut App) -> Result<(), ServiceFailure> + 'static,
    ) {
        self.on_replay = Some(Rc::new(listener));
    }

    pub fn set_on_enable_history(&mut self, listener: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_enable_history = Some(Rc::new(listener));
    }

    pub fn set_on_open_settings(&mut self, listener: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_open_settings = Some(Rc::new(listener));
    }

    pub fn set_on_cleared(&mut self, listener: impl Fn(usize, &mut Window, &mut App) + 'static) {
        self.on_cleared = Some(Rc::new(listener));
    }

    pub fn apply_retention(&mut self, retention: HistoryRetention, cx: &mut Context<Self>) {
        let was_enabled = self.state.retention.save_history;
        let pruned = self.state.apply_retention(retention);
        if !retention.save_history {
            self.search_field.clear();
            self.last_feedback = None;
            if was_enabled {
                self.last_focus = self.enable_history_focus.clone();
            }
        } else if !was_enabled {
            self.last_focus = self.search_focus.clone();
        }
        if pruned > 0 {
            self.sync_entry_focus_handles(cx);
        }
        cx.notify();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_reference_time(
        &mut self,
        reference_now_secs: i64,
        utc_offset_seconds: i32,
        cx: &mut Context<Self>,
    ) {
        self.state.reference_now_secs = reference_now_secs;
        self.state.utc_offset_seconds = utc_offset_seconds;
        self.state.prune();
        self.sync_entry_focus_handles(cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub fn record_entry(&mut self, entry: HistoryEntry, cx: &mut Context<Self>) -> bool {
        let saved = self.state.record_entry(entry);
        if saved {
            self.sync_entry_focus_handles(cx);
            cx.notify();
        }
        saved
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn import_migrated_json(
        &mut self,
        json: &str,
        cx: &mut Context<Self>,
    ) -> Result<usize, HistoryLoadError> {
        let next_id = self
            .state
            .entries
            .iter()
            .map(|entry| entry.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        match parse_migrated_history_json(json, next_id) {
            Ok(parsed) => {
                let imported = self.state.import_migrated_entries(parsed);
                self.sync_entry_focus_handles(cx);
                cx.notify();
                Ok(imported)
            }
            Err(error) => {
                self.notifications.push_failure(error.to_service_failure());
                cx.notify();
                Err(error)
            }
        }
    }

    pub fn request_clear_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.entries.is_empty() {
            return;
        }
        self.dialog_return_focus = window.focused(cx);
        self.clear_dialog = Some(clear_history_dialog());
        self.dialog_cancel_focus.focus(window);
        cx.notify();
    }

    fn close_clear_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_dialog = None;
        if let Some(focus) = self.dialog_return_focus.take() {
            focus.focus(window);
        }
        cx.notify();
    }

    fn confirm_clear_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let removed = self.state.clear();
        self.last_feedback = None;
        self.search_field.clear();
        self.sync_entry_focus_handles(cx);
        self.clear_dialog = None;
        if let Some(focus) = self.dialog_return_focus.take() {
            focus.focus(window);
        }
        if removed > 0 {
            self.notifications.push_notice(
                NotificationSeverity::Success,
                "history_cleared",
                "History cleared",
                "All saved dictations were removed from this device.",
            );
            if let Some(callback) = self.on_cleared.clone() {
                callback(removed, window, cx);
            }
        }
        cx.notify();
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_field.value().is_empty() {
            self.search_field.clear();
            self.search_focus.focus(window);
            cx.notify();
        }
    }

    fn copy_entry(&mut self, entry_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self
            .state
            .entries
            .iter()
            .find(|item| item.id == entry_id)
            .cloned()
        else {
            return;
        };
        let result = match self.on_copy.clone() {
            Some(callback) => callback(&entry, window, cx),
            None => Ok(()),
        };
        match result {
            Ok(()) => {
                self.last_feedback = Some(EntryActionFeedback::Copied(entry_id));
                self.notifications.push_notice(
                    NotificationSeverity::Success,
                    "history_copied",
                    "Copied to clipboard",
                    "The selected dictation was copied.",
                );
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn replay_entry(&mut self, entry_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self
            .state
            .entries
            .iter()
            .find(|item| item.id == entry_id)
            .cloned()
        else {
            return;
        };
        let result = match self.on_replay.clone() {
            Some(callback) => callback(&entry, window, cx),
            None => Ok(()),
        };
        match result {
            Ok(()) => {
                self.last_feedback = Some(EntryActionFeedback::Replayed(entry_id));
                self.notifications.push_notice(
                    NotificationSeverity::Success,
                    "history_replayed",
                    "Replay requested",
                    "The selected dictation was queued for replay.",
                );
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    pub fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.retention.save_history {
            self.last_focus.focus(window);
        } else {
            self.enable_history_focus.focus(window);
        }
        cx.notify();
    }

    /// Dismiss open clear-history dialog, topmost notification, or active search query.
    pub fn dismiss_active(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.clear_dialog.is_some() {
            self.close_clear_dialog(window, cx);
            return true;
        }
        if self.notifications.dismiss_topmost().is_some() {
            cx.notify();
            return true;
        }
        if !self.search_field.value().is_empty() {
            self.clear_search(window, cx);
            return true;
        }
        false
    }

    #[allow(dead_code)]
    pub fn state(&self) -> &HistoryState {
        &self.state
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn entry_count(&self) -> usize {
        self.state.entries.len()
    }

    #[cfg(test)]
    pub fn search_query(&self) -> &str {
        self.search_field.value()
    }

    #[cfg(test)]
    pub fn last_feedback(&self) -> Option<EntryActionFeedback> {
        self.last_feedback
    }

    #[cfg(test)]
    pub fn notifications(&self) -> &NotificationCenter {
        &self.notifications
    }

    /// Accessibility metadata for the History controls, date groups, empty
    /// states and per-entry actions.
    ///
    /// Privacy: never includes raw transcript text, raw speech text, or the
    /// search query string.
    pub fn accessible_nodes(&self) -> Vec<AccessibilityNode> {
        let mut nodes = Vec::new();
        for item in self.notifications.items() {
            let id = format!("history-notification-{}", item.id().get());
            nodes.push(
                AccessibilityNode::new(id, AccessibleRole::Alert, item.title())
                    .description(item.message()),
            );
        }

        let enabled = self.state.retention.save_history;
        let has_query = !self.search_field.value().trim().is_empty();
        let has_entries = !self.state.entries.is_empty();

        nodes.push(
            AccessibilityNode::new(
                "history-search",
                AccessibleRole::TextField,
                "Search history",
            )
            .description("Filter saved dictations by transcript, app, or model.")
            .state(AccessibleState {
                focusable: enabled,
                disabled: !enabled,
                ..Default::default()
            })
            .tab_stop(enabled),
        );

        if enabled && has_query {
            nodes.push(
                AccessibilityNode::new(
                    "history-clear-search",
                    AccessibleRole::Button,
                    "Clear search",
                )
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
            );
        }

        nodes.push(
            AccessibilityNode::new(
                "history-open-settings",
                AccessibleRole::Button,
                "History settings",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );

        nodes.push(
            AccessibilityNode::new("history-clear-all", AccessibleRole::Button, "Clear history")
                .state(AccessibleState {
                    focusable: has_entries,
                    disabled: !has_entries,
                    ..Default::default()
                })
                .tab_stop(has_entries),
        );

        match self.state.empty_state(self.search_field.value()) {
            Some(HistoryEmptyState::Disabled { .. }) => {
                nodes.push(
                    AccessibilityNode::new(
                        "history-empty-disabled",
                        AccessibleRole::Status,
                        "Dictation history is off",
                    )
                    .description("Keep transcripts locally with limits you choose in Settings."),
                );
                nodes.push(
                    AccessibilityNode::new(
                        "history-enable-history",
                        AccessibleRole::Button,
                        "Turn on history",
                    )
                    .state(AccessibleState {
                        focusable: true,
                        ..Default::default()
                    })
                    .tab_stop(true),
                );
            }
            Some(HistoryEmptyState::NoMatches) => {
                nodes.push(
                    AccessibilityNode::new(
                        "history-empty-no-matches",
                        AccessibleRole::Status,
                        "No matching dictations",
                    )
                    .description("Try searching for a different word, app, or model."),
                );
                nodes.push(
                    AccessibilityNode::new(
                        "history-empty-clear-search",
                        AccessibleRole::Button,
                        "Clear search",
                    )
                    .state(AccessibleState {
                        focusable: true,
                        ..Default::default()
                    })
                    .tab_stop(true),
                );
            }
            Some(HistoryEmptyState::NoDictations) => {
                nodes.push(
                    AccessibilityNode::new(
                        "history-empty-ready",
                        AccessibleRole::Status,
                        "No saved dictations yet",
                    )
                    .description(
                        "Completed dictations appear here grouped by date when history is enabled.",
                    ),
                );
            }
            None => {
                for group in self.state.grouped_entries(self.search_field.value()) {
                    nodes.push(AccessibilityNode::new(
                        format!("history-group-{}", group.bucket.selector_slug()),
                        AccessibleRole::Region,
                        group.heading,
                    ));
                    for (index, entry) in group.entries.iter().enumerate() {
                        nodes.push(
                            AccessibilityNode::new(
                                format!("history-entry-{}", entry.id),
                                AccessibleRole::Status,
                                format!("Saved dictation {}", index + 1),
                            )
                            .description(entry.metadata_summary(self.state.utc_offset_seconds)),
                        );
                        nodes.push(
                            AccessibilityNode::new(
                                format!("history-copy-{}", entry.id),
                                AccessibleRole::Button,
                                "Copy",
                            )
                            .description(format!("Copy saved dictation {}", index + 1))
                            .state(AccessibleState {
                                focusable: true,
                                ..Default::default()
                            })
                            .tab_stop(true),
                        );
                        nodes.push(
                            AccessibilityNode::new(
                                format!("history-replay-{}", entry.id),
                                AccessibleRole::Button,
                                "Replay",
                            )
                            .description(format!("Replay saved dictation {}", index + 1))
                            .state(AccessibleState {
                                focusable: true,
                                ..Default::default()
                            })
                            .tab_stop(true),
                        );
                    }
                }
            }
        }

        nodes
    }
}

impl Render for HistoryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let enabled = self.state.retention.save_history;
        let has_query = !self.search_field.value().trim().is_empty();
        let has_entries = !self.state.entries.is_empty();
        let notifications: Vec<_> = self.notifications.items().to_vec();
        let on_enable_history = self.on_enable_history.clone();
        let on_open_settings = self.on_open_settings.clone();
        let active_dialog = self.clear_dialog;

        let search_input = TextField::new(
            theme,
            "history-search",
            self.search_field.clone(),
            self.search_focus.clone(),
        )
        .placeholder("Search history by text, app, or model")
        .disabled(!enabled)
        .on_change(cx.listener(|this, next: &TextFieldState, _, cx| {
            this.search_field = next.clone();
            cx.notify();
        }));

        let toolbar = div()
            .id("history-toolbar")
            .debug_selector(|| "history-toolbar".to_owned())
            .flex()
            .flex_col()
            .gap(px(theme.spacing.sm))
            .p(px(theme.spacing.md))
            .rounded(px(theme.radii.panel))
            .border_1()
            .border_color(theme.palette.border)
            .bg(theme.palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.sm))
                    .child(div().flex_1().child(search_input))
                    .when(enabled && has_query, |row| {
                        row.child(
                            Button::new(
                                theme,
                                "history-clear-search",
                                "Clear",
                                self.clear_search_focus.clone(),
                            )
                            .variant(ButtonVariant::Secondary)
                            .compact(true)
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.clear_search(window, cx);
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap(px(theme.spacing.sm))
                    .child(
                        div()
                            .id("history-retention-summary")
                            .debug_selector(|| "history-retention-summary".to_owned())
                            .text_token(theme.typography.caption)
                            .text_color(theme.palette.text_secondary)
                            .child(self.state.retention.summary_label()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(theme.spacing.sm))
                            .child(
                                Button::new(
                                    theme,
                                    "history-open-settings",
                                    "History settings",
                                    self.open_settings_focus.clone(),
                                )
                                .variant(ButtonVariant::Secondary)
                                .compact(true)
                                .on_click(move |_, window, cx| {
                                    if let Some(callback) = &on_open_settings {
                                        callback(window, cx);
                                    }
                                }),
                            )
                            .child(
                                Button::new(
                                    theme,
                                    "history-clear-all",
                                    "Clear history",
                                    self.clear_all_focus.clone(),
                                )
                                .variant(ButtonVariant::Destructive)
                                .compact(true)
                                .disabled(!has_entries)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.request_clear_history(window, cx);
                                    },
                                )),
                            ),
                    ),
            );

        let body = match self.state.empty_state(self.search_field.value()) {
            Some(HistoryEmptyState::Disabled { retained_entries }) => div()
                .id("history-empty-disabled")
                .debug_selector(|| "history-empty-disabled".to_owned())
                .flex()
                .flex_col()
                .gap(px(theme.spacing.sm))
                .p(px(theme.spacing.lg))
                .rounded(px(theme.radii.panel))
                .border_1()
                .border_color(theme.palette.border)
                .bg(theme.palette.surface)
                .child(
                    div()
                        .text_token(theme.typography.heading)
                        .text_color(theme.palette.text_primary)
                        .child("Dictation history is off"),
                )
                .child(
                    div()
                        .text_token(theme.typography.small)
                        .text_color(theme.palette.text_secondary)
                        .whitespace_normal()
                        .child("Keep transcripts locally with limits you choose in Settings."),
                )
                .when(retained_entries > 0, |panel| {
                    panel.child(
                        div()
                            .id("history-retained-note")
                            .debug_selector(|| "history-retained-note".to_owned())
                            .text_token(theme.typography.caption)
                            .text_color(theme.palette.text_secondary)
                            .whitespace_normal()
                            .child(
                                "Existing entries stay private until history is turned back on or cleared.",
                            ),
                    )
                })
                .child(
                    div().flex().child(
                        Button::new(
                            theme,
                            "history-enable-history",
                            "Turn on history",
                            self.enable_history_focus.clone(),
                        )
                        .variant(ButtonVariant::Primary)
                        .compact(true)
                        .on_click(move |_, window, cx| {
                            if let Some(callback) = &on_enable_history {
                                callback(window, cx);
                            }
                        }),
                    ),
                ),
            Some(HistoryEmptyState::NoMatches) => div()
                .id("history-empty-no-matches")
                .debug_selector(|| "history-empty-no-matches".to_owned())
                .flex()
                .flex_col()
                .gap(px(theme.spacing.sm))
                .p(px(theme.spacing.lg))
                .rounded(px(theme.radii.panel))
                .border_1()
                .border_color(theme.palette.border)
                .bg(theme.palette.surface)
                .child(
                    div()
                        .text_token(theme.typography.heading)
                        .text_color(theme.palette.text_primary)
                        .child("No matching dictations"),
                )
                .child(
                    div()
                        .text_token(theme.typography.small)
                        .text_color(theme.palette.text_secondary)
                        .whitespace_normal()
                        .child("Try searching for a different word, app, or model."),
                )
                .child(
                    div().flex().child(
                        Button::new(
                            theme,
                            "history-empty-clear-search",
                            "Clear search",
                            self.empty_clear_search_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.clear_search(window, cx);
                        })),
                    ),
                ),
            Some(HistoryEmptyState::NoDictations) => div()
                .id("history-empty-ready")
                .debug_selector(|| "history-empty-ready".to_owned())
                .flex()
                .flex_col()
                .gap(px(theme.spacing.xs))
                .p(px(theme.spacing.lg))
                .rounded(px(theme.radii.panel))
                .border_1()
                .border_color(theme.palette.border)
                .bg(theme.palette.surface)
                .child(
                    div()
                        .text_token(theme.typography.heading)
                        .text_color(theme.palette.text_primary)
                        .child("No saved dictations yet"),
                )
                .child(
                    div()
                        .text_token(theme.typography.small)
                        .text_color(theme.palette.text_secondary)
                        .whitespace_normal()
                        .child(
                            "Completed dictations appear here grouped by date when history is enabled.",
                        ),
                ),
            None => {
                let groups = self.state.grouped_entries(self.search_field.value());
                let utc_offset = self.state.utc_offset_seconds;
                let last_feedback = self.last_feedback;
                div()
                    .id("history-groups")
                    .debug_selector(|| "history-groups".to_owned())
                    .flex()
                    .flex_col()
                    .gap(px(theme.spacing.md))
                    .children(groups.into_iter().map(|group| {
                        let group_id = format!("history-group-{}", group.bucket.selector_slug());
                        let group_selector = group_id.clone();
                        div()
                            .id(SharedString::from(group_id))
                            .debug_selector(move || group_selector.clone())
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.sm))
                            .p(px(theme.spacing.md))
                            .rounded(px(theme.radii.panel))
                            .border_1()
                            .border_color(theme.palette.border)
                            .bg(theme.palette.surface)
                            .child(
                                div()
                                    .text_token(theme.typography.caption)
                                    .text_color(theme.palette.text_secondary)
                                    .child(group.heading.to_uppercase()),
                            )
                            .children(group.entries.into_iter().map(|entry| {
                                let entry_id = entry.id;
                                let row_id = format!("history-entry-{entry_id}");
                                let row_selector = row_id.clone();
                                let copy_id = format!("history-copy-{entry_id}");
                                let replay_id = format!("history-replay-{entry_id}");
                                let copy_focus = self
                                    .entry_copy_focus
                                    .get(&entry_id)
                                    .cloned()
                                    .unwrap_or_else(|| self.search_focus.clone());
                                let replay_focus = self
                                    .entry_replay_focus
                                    .get(&entry_id)
                                    .cloned()
                                    .unwrap_or_else(|| self.search_focus.clone());
                                let copy_label =
                                    if last_feedback == Some(EntryActionFeedback::Copied(entry_id))
                                    {
                                        "Copied"
                                    } else {
                                        "Copy"
                                    };
                                let replay_label = if last_feedback
                                    == Some(EntryActionFeedback::Replayed(entry_id))
                                {
                                    "Replayed"
                                } else {
                                    "Replay"
                                };
                                div()
                                    .id(SharedString::from(row_id))
                                    .debug_selector(move || row_selector.clone())
                                    .flex()
                                    .flex_col()
                                    .gap(px(theme.spacing.xs))
                                    .p(px(theme.spacing.sm))
                                    .rounded(px(theme.radii.control))
                                    .border_1()
                                    .border_color(theme.palette.border)
                                    .bg(theme.palette.canvas)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .justify_between()
                                            .items_center()
                                            .gap(px(theme.spacing.xs))
                                            .child(
                                                div()
                                                    .text_token(theme.typography.caption)
                                                    .text_color(theme.palette.text_secondary)
                                                    .child(entry.metadata_summary(utc_offset)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .gap(px(theme.spacing.xs))
                                                    .child(
                                                        Button::new(
                                                            theme,
                                                            copy_id,
                                                            copy_label,
                                                            copy_focus,
                                                        )
                                                        .variant(ButtonVariant::Secondary)
                                                        .compact(true)
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.copy_entry(
                                                                    entry_id, window, cx,
                                                                );
                                                            },
                                                        )),
                                                    )
                                                    .child(
                                                        Button::new(
                                                            theme,
                                                            replay_id,
                                                            replay_label,
                                                            replay_focus,
                                                        )
                                                        .variant(ButtonVariant::Secondary)
                                                        .compact(true)
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.replay_entry(
                                                                    entry_id, window, cx,
                                                                );
                                                            },
                                                        )),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_token(theme.typography.small)
                                            .text_color(theme.palette.text_primary)
                                            .whitespace_normal()
                                            .child(entry.preview_text()),
                                    )
                            }))
                    }))
            }
        };

        div()
            .id("voxa-history-view")
            .debug_selector(|| "voxa-history-view".to_owned())
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .gap(px(theme.spacing.md))
            .overflow_y_scroll()
            .children(notifications.into_iter().map(|item| {
                let id = item.id();
                let banner_id = format!("history-notification-{}", id.get());
                NotificationBanner::new(theme, banner_id, item).on_dismiss(cx.listener(
                    move |this, _, _, cx| {
                        this.notifications.dismiss(id);
                        cx.notify();
                    },
                ))
            }))
            .child(toolbar)
            .child(body)
            .when_some(active_dialog, |root, dialog| {
                root.child(
                    ModalDialog::new(
                        theme,
                        dialog,
                        self.dialog_confirm_focus.clone(),
                        self.dialog_cancel_focus.clone(),
                    )
                    .on_confirm(cx.listener(|this, _, window, cx| {
                        this.confirm_clear_history(window, cx);
                    }))
                    .on_cancel(cx.listener(|this, _, window, cx| {
                        this.close_clear_dialog(window, cx);
                    })),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeAppearance;
    use gpui::{
        Bounds, Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    };
    use std::cell::RefCell;

    const REF_NOW: i64 = 1_776_006_000; // 2026-04-12 15:00:00 UTC

    fn open_history_view(
        cx: &mut TestAppContext,
        initial_state: HistoryState,
    ) -> (gpui::Entity<HistoryView>, VisualTestContext) {
        let bounds = Bounds::new(Point::default(), Size::new(px(640.), px(760.)));
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        cx.new(|cx| HistoryView::new(Theme::light(), initial_state, window, cx))
                    },
                )
            })
            .expect("history window opens");
        let view = handle.root(cx).expect("history root");
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (view, visual)
    }

    #[test]
    fn groups_saved_dictations_by_today_yesterday_and_earlier_dates_newest_first() {
        let mut state = HistoryState {
            retention: HistoryRetention {
                save_history: true,
                save_raw: true,
                history_limit: 50,
                history_days: 0,
            },
            entries: vec![
                HistoryEntry::new(1, REF_NOW - 7200, "Earlier today"),
                HistoryEntry::new(2, REF_NOW - 300, "Most recent today"),
                HistoryEntry::new(3, REF_NOW - SECONDS_PER_DAY - 600, "Yesterday entry"),
                HistoryEntry::new(4, REF_NOW - 5 * SECONDS_PER_DAY, "Five days ago"),
            ],
            reference_now_secs: REF_NOW,
            utc_offset_seconds: 0,
        };
        state.prune();

        let groups = state.grouped_entries("");
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].bucket, DateBucket::Today);
        assert_eq!(groups[0].heading, "Today");
        assert_eq!(
            groups[0]
                .entries
                .iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );

        assert_eq!(groups[1].bucket, DateBucket::Yesterday);
        assert_eq!(groups[1].heading, "Yesterday");
        assert_eq!(groups[1].entries[0].id, 3);

        assert_eq!(
            groups[2].bucket,
            DateBucket::Earlier(CivilDate {
                year: 2026,
                month: 4,
                day: 7,
            })
        );
        assert_eq!(groups[2].heading, "April 7, 2026");
        assert_eq!(groups[2].entries[0].id, 4);
    }

    #[test]
    fn migrated_history_json_parses_legacy_schema_and_enforces_invariants() {
        let json = r#"{
            "version": 1,
            "entries": [
                {
                    "date": "2026-04-12T14:30:00Z",
                    "text": "Migrated release note",
                    "raw": "migrated release note",
                    "seconds": 2.5,
                    "decode": 0.4,
                    "cleanup": 0.1,
                    "model": "Parakeet English",
                    "language": "en",
                    "app": "Notes",
                    "file": false
                },
                {
                    "date": 1775919600,
                    "text": "Live meeting summary",
                    "seconds": 120.0,
                    "decode": -1,
                    "file": true
                }
            ]
        }"#;

        let entries = parse_migrated_history_json(json, 100).expect("valid migrated json");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, 100);
        assert_eq!(entries[0].text, "Migrated release note");
        assert_eq!(entries[0].raw.as_deref(), Some("migrated release note"));
        assert_eq!(entries[0].word_count, 3);
        assert_eq!(entries[0].model.as_deref(), Some("Parakeet English"));
        assert_eq!(entries[0].app.as_deref(), Some("Notes"));
        assert!(entries[0].migrated);
        assert!(!entries[0].file);

        assert_eq!(entries[1].id, 101);
        assert_eq!(entries[1].decode, Some(-1.0));
        assert!(entries[1].file);
        assert!(entries[1].migrated);

        // Negative decode on non-file entry must be rejected (matches tools/migrate.py).
        let invalid_decode = r#"{
            "version": 1,
            "entries": [{"date": "2026-04-12T14:30:00Z", "text": "bad", "decode": -1, "file": false}]
        }"#;
        assert_eq!(
            parse_migrated_history_json(invalid_decode, 1),
            Err(HistoryLoadError::InvalidEntry)
        );

        // Unsupported version must be rejected.
        let future_version = r#"{"version": 99, "entries": []}"#;
        assert_eq!(
            parse_migrated_history_json(future_version, 1),
            Err(HistoryLoadError::UnsupportedVersion)
        );
    }

    #[test]
    fn retention_settings_prune_by_age_and_limit_and_preserve_entries_when_disabled() {
        let mut state = HistoryState {
            retention: HistoryRetention {
                save_history: true,
                save_raw: false,
                history_limit: 10,
                history_days: 7,
            },
            entries: Vec::new(),
            reference_now_secs: REF_NOW,
            utc_offset_seconds: 0,
        };

        // Record an entry with raw text while save_raw is false -> raw stripped.
        assert!(state.record_entry(
            HistoryEntry::new(1, REF_NOW - 60, "Fresh dictation").with_raw("fresh dictation")
        ));
        assert_eq!(state.entries[0].raw, None);

        // Import 12 recent entries plus 1 expired entry (10 days old).
        let mut migrated = Vec::new();
        for i in 0..12_u64 {
            migrated.push(HistoryEntry::new(
                10 + i,
                REF_NOW - 120 - (i as i64 * 60),
                format!("Entry {i}"),
            ));
        }
        migrated.push(HistoryEntry::new(
            99,
            REF_NOW - 10 * SECONDS_PER_DAY,
            "Expired entry",
        ));
        state.import_migrated_entries(migrated);

        // Age cutoff drops id=99, count limit caps at 10 newest entries.
        assert_eq!(state.entries.len(), 10);
        assert!(state.entries.iter().all(|e| e.id != 99));
        assert_eq!(state.entries[0].id, 1);

        // Disabling save_history hides entries without deleting them and blocks new saves.
        state.apply_retention(HistoryRetention {
            save_history: false,
            save_raw: false,
            history_limit: 10,
            history_days: 7,
        });
        assert_eq!(state.entries.len(), 10);
        assert!(state.grouped_entries("").is_empty());
        assert_eq!(
            state.empty_state(""),
            Some(HistoryEmptyState::Disabled {
                retained_entries: 10
            })
        );
        assert!(!state.record_entry(HistoryEntry::new(200, REF_NOW, "Must not save")));
        assert_eq!(state.entries.len(), 10);
    }

    #[test]
    fn debug_output_redacts_transcript_and_raw_speech_text() {
        let entry = HistoryEntry::new(7, REF_NOW, "secret medical note")
            .with_raw("secret raw utterance")
            .with_app("Notes");
        let debug = format!("{entry:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("secret medical note"));
        assert!(!debug.contains("secret raw utterance"));
        assert!(debug.contains("Notes"));
    }

    #[gpui::test]
    fn search_filters_by_text_app_model_and_shows_empty_search_and_clear(cx: &mut TestAppContext) {
        let state = HistoryState {
            retention: HistoryRetention {
                save_history: true,
                save_raw: true,
                history_limit: 50,
                history_days: 0,
            },
            entries: vec![
                HistoryEntry::new(1, REF_NOW - 60, "Quarterly roadmap update")
                    .with_app("Notes")
                    .with_model("Parakeet English"),
                HistoryEntry::new(2, REF_NOW - SECONDS_PER_DAY, "Ship the release build")
                    .with_app("Terminal")
                    .with_model("Whisper Base"),
            ],
            reference_now_secs: REF_NOW,
            utc_offset_seconds: 0,
        };
        let (view, mut visual) = open_history_view(cx, state);

        // Both date groups visible initially.
        assert!(visual.debug_bounds("history-group-today").is_some());
        assert!(visual.debug_bounds("history-group-yesterday").is_some());
        assert!(visual.debug_bounds("history-entry-1").is_some());
        assert!(visual.debug_bounds("history-entry-2").is_some());

        // Search by model name (case-insensitive) narrows to Yesterday entry only.
        let search_center = visual.debug_bounds("history-search").unwrap().center();
        visual.simulate_click(search_center, Default::default());
        visual.simulate_keystrokes("w h i s p e r");
        visual.update(|window, cx| {
            let history = view.read(cx);
            assert_eq!(history.search_query(), "whisper");
            let groups = history.state().grouped_entries(history.search_query());
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].bucket, DateBucket::Yesterday);
            assert_eq!(groups[0].entries.len(), 1);
            assert_eq!(groups[0].entries[0].id, 2);
            let nodes = history.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| n.id == "history-entry-2"));
            assert!(!nodes.iter().any(|n| n.id == "history-entry-1"));
            // Privacy: search query and transcript must not appear in a11y nodes.
            for node in &nodes {
                assert!(!node.name.contains("Ship the release"));
                assert!(!node.name.contains("whisper"));
            }
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("history-entry-2").is_some());

        // Type unmatched text -> distinct "No matching dictations" empty state.
        visual.simulate_keystrokes(" z z z");
        visual.update(|window, cx| {
            let nodes = view.read(cx).accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| n.id == "history-empty-no-matches"));
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("history-empty-no-matches").is_some());

        // Clicking Clear search restores all entries.
        let clear_center = visual
            .debug_bounds("history-empty-clear-search")
            .unwrap()
            .center();
        visual.simulate_click(clear_center, Default::default());
        visual.update(|window, cx| {
            assert_eq!(view.read(cx).search_query(), "");
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("history-entry-1").is_some());
        assert!(visual.debug_bounds("history-entry-2").is_some());
    }

    #[gpui::test]
    fn explicit_copy_and_replay_actions_fire_callbacks_and_surface_redacted_feedback(
        cx: &mut TestAppContext,
    ) {
        let state = HistoryState {
            retention: HistoryRetention {
                save_history: true,
                save_raw: false,
                history_limit: 50,
                history_days: 0,
            },
            entries: vec![
                HistoryEntry::new(42, REF_NOW - 30, "Private dictation phrase").with_app("Mail"),
            ],
            reference_now_secs: REF_NOW,
            utc_offset_seconds: 0,
        };
        let (view, mut visual) = open_history_view(cx, state);

        let copied = Rc::new(RefCell::new(Vec::<u64>::new()));
        let replayed = Rc::new(RefCell::new(Vec::<u64>::new()));
        let copied_clone = copied.clone();
        let replayed_clone = replayed.clone();

        visual.update(|_, cx| {
            view.update(cx, |view, _| {
                view.set_on_copy(move |entry, _, _| {
                    copied_clone.borrow_mut().push(entry.id);
                    Ok(())
                });
                view.set_on_replay(move |entry, _, _| {
                    replayed_clone.borrow_mut().push(entry.id);
                    Ok(())
                });
            });
        });

        // Neither action fires before explicit user interaction.
        assert!(copied.borrow().is_empty());
        assert!(replayed.borrow().is_empty());

        let copy_btn = visual.debug_bounds("history-copy-42").unwrap().center();
        visual.simulate_click(copy_btn, Default::default());
        assert_eq!(*copied.borrow(), vec![42]);
        assert!(replayed.borrow().is_empty());
        visual.update(|window, cx| {
            assert_eq!(
                view.read(cx).last_feedback(),
                Some(EntryActionFeedback::Copied(42))
            );
            let summary = view.read(cx).notifications().diagnostic_summary();
            assert!(summary.contains("history_copied"));
            assert!(!summary.contains("Private dictation phrase"));
            let _ = window.draw(cx);
        });

        let replay_btn = visual.debug_bounds("history-replay-42").unwrap().center();
        visual.simulate_click(replay_btn, Default::default());
        assert_eq!(*replayed.borrow(), vec![42]);
        visual.update(|window, cx| {
            assert_eq!(
                view.read(cx).last_feedback(),
                Some(EntryActionFeedback::Replayed(42))
            );
            let summary = view.read(cx).notifications().diagnostic_summary();
            assert!(summary.contains("history_replayed"));
            assert!(!summary.contains("Private dictation phrase"));
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn clear_history_requires_confirmation_and_supports_light_and_dark_themes(
        cx: &mut TestAppContext,
    ) {
        let state = HistoryState {
            retention: HistoryRetention {
                save_history: true,
                save_raw: false,
                history_limit: 50,
                history_days: 0,
            },
            entries: vec![HistoryEntry::new(1, REF_NOW - 10, "Saved entry")],
            reference_now_secs: REF_NOW,
            utc_offset_seconds: 0,
        };
        let (view, mut visual) = open_history_view(cx, state);

        // Render in both Light and Dark themes and validate a11y nodes.
        for appearance in [ThemeAppearance::Light, ThemeAppearance::Dark] {
            visual.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.set_theme(Theme::from_appearance(appearance), cx);
                });
                let nodes = view.read(cx).accessible_nodes();
                assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
                let _ = window.draw(cx);
            });
        }

        // Open Clear history dialog and cancel -> entry preserved.
        let clear_btn = visual.debug_bounds("history-clear-all").unwrap().center();
        visual.simulate_click(clear_btn, Default::default());
        assert!(visual.debug_bounds("history-clear-dialog-card").is_some());
        let cancel_btn = visual
            .debug_bounds("history-clear-dialog-cancel")
            .unwrap()
            .center();
        visual.simulate_click(cancel_btn, Default::default());
        visual.update(|window, cx| {
            assert_eq!(view.read(cx).entry_count(), 1);
            let _ = window.draw(cx);
        });

        // Reopen and confirm -> entries cleared and empty-ready state shown.
        let clear_btn = visual.debug_bounds("history-clear-all").unwrap().center();
        visual.simulate_click(clear_btn, Default::default());
        let confirm_btn = visual
            .debug_bounds("history-clear-dialog-confirm")
            .unwrap()
            .center();
        visual.simulate_click(confirm_btn, Default::default());
        visual.update(|window, cx| {
            assert_eq!(view.read(cx).entry_count(), 0);
            let nodes = view.read(cx).accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| n.id == "history-empty-ready"));
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("history-empty-ready").is_some());
    }
}
