//! Minimal RFC 8259 JSON parser and serializer for `voxa-core` integrations.
//!
//! Keeps `voxa-core` free of external JSON dependencies while preserving exact
//! wire compatibility with the legacy CLI, HTTP API and MCP JSON-RPC surfaces.

use std::fmt::Write as _;

const MAX_JSON_DEPTH: usize = 64;

/// Numeric value preserving integer precision for JSON-RPC IDs and timestamps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JsonNumber {
    Int(i64),
    Float(f64),
}

impl Eq for JsonNumber {}

/// Dynamic JSON value used for integration request/response envelopes.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(JsonNumber),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub fn object(entries: Vec<(impl Into<String>, JsonValue)>) -> Self {
        Self::Object(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    pub fn int(value: i64) -> Self {
        Self::Number(JsonNumber::Int(value))
    }

    pub fn float(value: f64) -> Self {
        if value.is_finite() {
            Self::Number(JsonNumber::Float(value))
        } else {
            Self::Null
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(JsonNumber::Int(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(JsonNumber::Int(n)) => Some(*n as f64),
            Self::Number(JsonNumber::Float(f)) => Some(*f),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(entries) => entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(JsonNumber::Int(n)) => {
                let _ = write!(out, "{n}");
            }
            Self::Number(JsonNumber::Float(f)) => {
                if f.is_finite() {
                    let _ = write!(out, "{f}");
                } else {
                    out.push_str("null");
                }
            }
            Self::String(s) => {
                out.push('"');
                write_escaped_str(out, s);
                out.push('"');
            }
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(entries) => {
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    write_escaped_str(out, key);
                    out.push_str("\":");
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_escaped_str(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            control if control.is_control() => {
                let _ = write!(out, "\\u{:04x}", control as u32);
            }
            other => out.push(other),
        }
    }
}

/// Safe JSON parse error containing no input text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonParseError {
    InvalidSyntax,
    DepthExceeded,
    InvalidUtf8,
}

/// Parse a UTF-8 byte slice into a [`JsonValue`].
pub fn parse_json_slice(input: &[u8]) -> Result<JsonValue, JsonParseError> {
    let text = std::str::from_utf8(input).map_err(|_| JsonParseError::InvalidUtf8)?;
    parse_json_str(text)
}

/// Parse a JSON string into a [`JsonValue`].
pub fn parse_json_str(input: &str) -> Result<JsonValue, JsonParseError> {
    let mut parser = Parser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(JsonParseError::InvalidSyntax);
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonParseError> {
        if depth > MAX_JSON_DEPTH {
            return Err(JsonParseError::DepthExceeded);
        }
        let Some(b) = self.peek() else {
            return Err(JsonParseError::InvalidSyntax);
        };
        match b {
            b'n' => self.parse_literal(b"null", JsonValue::Null),
            b't' => self.parse_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.parse_literal(b"false", JsonValue::Bool(false)),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(JsonParseError::InvalidSyntax),
        }
    }

    fn parse_literal(
        &mut self,
        expected: &[u8],
        value: JsonValue,
    ) -> Result<JsonValue, JsonParseError> {
        if self.bytes[self.pos..].starts_with(expected) {
            self.pos += expected.len();
            Ok(value)
        } else {
            Err(JsonParseError::InvalidSyntax)
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonParseError> {
        if self.peek() != Some(b'"') {
            return Err(JsonParseError::InvalidSyntax);
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(&esc) = self.bytes.get(self.pos) else {
                        return Err(JsonParseError::InvalidSyntax);
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if !self.bytes[self.pos..].starts_with(b"\\u") {
                                    return Err(JsonParseError::InvalidSyntax);
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(JsonParseError::InvalidSyntax);
                                }
                                let combined = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                let ch = char::from_u32(combined)
                                    .ok_or(JsonParseError::InvalidSyntax)?;
                                out.push(ch);
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return Err(JsonParseError::InvalidSyntax);
                            } else {
                                let ch = char::from_u32(code as u32)
                                    .ok_or(JsonParseError::InvalidSyntax)?;
                                out.push(ch);
                            }
                        }
                        _ => return Err(JsonParseError::InvalidSyntax),
                    }
                }
                0x00..=0x1F => return Err(JsonParseError::InvalidSyntax),
                _ => {
                    let rest = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| JsonParseError::InvalidUtf8)?;
                    let ch = rest.chars().next().ok_or(JsonParseError::InvalidSyntax)?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err(JsonParseError::InvalidSyntax)
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonParseError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(JsonParseError::InvalidSyntax);
        }
        let slice = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| JsonParseError::InvalidSyntax)?;
        let value = u16::from_str_radix(slice, 16).map_err(|_| JsonParseError::InvalidSyntax)?;
        self.pos += 4;
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(JsonParseError::InvalidSyntax);
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(JsonParseError::InvalidSyntax),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonParseError::InvalidSyntax);
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonParseError::InvalidSyntax);
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| JsonParseError::InvalidSyntax)?;
        if !is_float && let Ok(int_val) = raw.parse::<i64>() {
            return Ok(JsonValue::Number(JsonNumber::Int(int_val)));
        }
        let float_val = raw
            .parse::<f64>()
            .map_err(|_| JsonParseError::InvalidSyntax)?;
        if !float_val.is_finite() {
            return Err(JsonParseError::InvalidSyntax);
        }
        Ok(JsonValue::Number(JsonNumber::Float(float_val)))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonParseError> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(JsonParseError::InvalidSyntax),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonParseError> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(JsonParseError::InvalidSyntax);
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.parse_value(depth)?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(JsonParseError::InvalidSyntax),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_surrogates() {
        let parsed = parse_json_str(
            r#"{"id":1,"ok":true,"empty":null,"pi":3.5,"arr":[1,"a\"b\nc","\uD83D\uDE00"]}"#,
        )
        .unwrap();
        assert_eq!(parsed.get("id").and_then(JsonValue::as_i64), Some(1));
        assert_eq!(parsed.get("ok").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(parsed.get("pi").and_then(JsonValue::as_f64), Some(3.5));
        let arr = parsed.get("arr").and_then(JsonValue::as_array).unwrap();
        assert_eq!(arr[1].as_str(), Some("a\"b\nc"));
        assert_eq!(arr[2].as_str(), Some("😀"));
        let reparsed = parse_json_str(&parsed.to_json_string()).unwrap();
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn rejects_malformed_and_deep_nesting() {
        assert!(parse_json_str("{bad}").is_err());
        assert!(parse_json_str("01").is_err());
        assert!(parse_json_str("true false").is_err());
        let deep = "[".repeat(80) + &"]".repeat(80);
        assert_eq!(parse_json_str(&deep), Err(JsonParseError::DepthExceeded));
    }
}
